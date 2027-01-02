//! `completion.hold` [ORB-23322]: the rules that lower a completion-authorized
//! run's `done` to `review`.
//!
//! Completion stays an explicit per-invocation grant
//! ([`orbit_types::workflow::CompletionPolicy`]); these rules can only hold it
//! back. `pr_complete` evaluates them against the files the pull request
//! changes before it merges anything, and final recovery against the task
//! alone before it settles a `complete_no_diff` as `done`. Local delivery
//! evaluates them in `git_merge` before the candidate lands on the base, and
//! an owner's landing of a claimed leaf under
//! `workflow.distributed_completion = "done"` evaluates them before it
//! merges or fast-forwards anything [ORB-23365].

use orbit_common::OrbitError;
use orbit_common::fs::path_filter::PathFilter;
use orbit_types::plugin::is_sha1_commit_id;
use orbit_types::task::{Task, TaskComment, TaskDecision, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{
    COMPLETION_HELD_EVENT, COMPLETION_HOLD_PENDING_EVENT, COMPLETION_HOLD_RECONCILED_EVENT,
    CompletionHold, CompletionHoldField, CompletionHoldPublicationGate,
    CompletionHoldReconciliationProvenance, CompletionHoldRule, PrAutoFixBlocker, PrAutoFixPush,
    SOURCE_REPAIR_READMITTED, completion_hold_complexity_rank, completion_hold_gate_settled,
    current_completion_hold, has_pending_completion_hold_gate, normalize_instruction_tag,
    pending_source_repair_completion_hold, pr_auto_fix_pushes,
};
use serde_json::Value;
use std::path::Path;

use crate::context::{
    HostEnvironment, ReviewGate, RunLifecycle, TaskAutomationUpdate, VcsEnvironment,
};
use crate::executor::automation::input::input_string_field;
use crate::executor::automation::vcs::checks::fetch_merged_pull;
use crate::executor::automation::vcs::commit::handoff::load_handoff_context;
use crate::executor::automation::vcs::worktree::{Checkout, is_contained_in};

/// The merged pull request whose diff [`merged_pull_completion_hold`] reads.
pub struct MergedPullDiff<'a> {
    /// The merged head.
    pub head_sha: &'a str,
    /// The commit the pull request merged as.
    pub merge_commit: &'a str,
    /// The branch it merged into.
    pub base_branch: &'a str,
    /// Its head branch.
    pub head_branch: &'a str,
    /// Its number.
    pub pull_request: u64,
}

/// What a hold's `paths` rules are matched against.
pub(crate) enum ChangedPaths {
    /// The files the delivery changes.
    Read(Vec<String>),
    /// The changed files could not be read; a `paths` rule holds on it,
    /// because an unread diff cannot prove a risky path untouched.
    Unreadable(String),
    /// The delivery carries no diff of its own (a no-diff or already-landed
    /// completion); `paths` rules have nothing to match.
    NoDiff,
}

/// A completion-authorized run's hold policy, carried into the merge
/// driver so the candidate that can actually reach a merge request is
/// evaluated, not only the originally published head [ORB-23445].
#[derive(Clone)]
pub(crate) struct CompletionHoldCheck {
    pub(crate) rules: Vec<CompletionHoldRule>,
    pub(crate) tasks: Vec<Task>,
    pub(crate) run_id: String,
}

impl CompletionHoldCheck {
    /// Evaluate the rules against the diff of `candidate` into the input's
    /// base. `None` candidate fails closed through [`ChangedPaths::Unreadable`]
    /// when a `paths` rule is configured, mirroring the pre-drive check.
    pub(in crate::executor::automation::vcs) fn evaluate(
        &self,
        checkout: &Checkout<'_>,
        base: Option<&str>,
        base_sync_local: bool,
        candidate: Option<&str>,
    ) -> Result<Option<CompletionHold>, OrbitError> {
        let changed = pull_request_changed_paths(checkout, base, base_sync_local, candidate);
        evaluate_completion_hold(&self.rules, &self.tasks, &changed, &self.run_id)
    }
}

/// The first rule, in configured order, that holds any task of the bundle:
/// within a rule, `paths`, then `complexity_at_least`, `types` and `tags`.
pub(crate) fn evaluate_completion_hold(
    rules: &[CompletionHoldRule],
    tasks: &[Task],
    changed: &ChangedPaths,
    run_id: &str,
) -> Result<Option<CompletionHold>, OrbitError> {
    evaluate_rules(rules, tasks, changed, run_id, None)
}

/// Re-evaluate every rule in its configured position. Only the exact match
/// recorded on this task may be consumed, once, by the successor run.
pub(super) fn remaining_hold(
    rules: &[CompletionHoldRule],
    task: &Task,
    changed: &ChangedPaths,
    run_id: &str,
    approved: Option<&CompletionHold>,
) -> Result<Option<CompletionHold>, OrbitError> {
    evaluate_rules(rules, std::slice::from_ref(task), changed, run_id, approved)
}

fn evaluate_rules(
    rules: &[CompletionHoldRule],
    tasks: &[Task],
    changed: &ChangedPaths,
    run_id: &str,
    mut approved: Option<&CompletionHold>,
) -> Result<Option<CompletionHold>, OrbitError> {
    for (index, rule) in rules.iter().enumerate() {
        let label = rule.label(index);
        let mut hold = |field, pattern: String, matched: String, task: Option<&Task>| {
            let found = CompletionHold {
                rule: label.clone(),
                field,
                pattern,
                matched,
                matched_task_id: task.map(|task| task.id.clone()),
                run_id: run_id.to_string(),
            };
            if approved.as_ref().is_some_and(|prior| {
                let mut recorded = found.clone();
                recorded.run_id.clone_from(&prior.run_id);
                // Single-task records can omit the bundle member.
                if prior.matched_task_id.is_none() && tasks.len() == 1 {
                    recorded.matched_task_id = None;
                }
                &recorded == *prior
            }) {
                approved = None;
                None
            } else {
                Some(found)
            }
        };
        if !rule.paths.is_empty() {
            match changed {
                ChangedPaths::Read(paths) => {
                    let key = format!("{label}.paths");
                    let filter = PathFilter::new(&key, &rule.paths)?;
                    for path in paths.iter().filter(|path| filter.matches(path)) {
                        for glob in rule.paths.iter().filter(|glob| !glob.starts_with('!')) {
                            if PathFilter::new(&key, std::slice::from_ref(glob))?.matches(path)
                                && let Some(found) = hold(
                                    CompletionHoldField::Paths,
                                    glob.clone(),
                                    path.clone(),
                                    None,
                                )
                            {
                                return Ok(Some(found));
                            }
                        }
                    }
                }
                ChangedPaths::Unreadable(reason) => {
                    return Ok(Some(CompletionHold {
                        rule: label,
                        field: CompletionHoldField::Paths,
                        pattern: rule.paths.join(", "),
                        matched: format!("changed files unreadable ({reason})"),
                        matched_task_id: None,
                        run_id: run_id.to_string(),
                    }));
                }
                ChangedPaths::NoDiff => {}
            }
        }
        if let Some(floor) = rule.complexity_at_least
            && let Some(rank) = completion_hold_complexity_rank(floor)
        {
            for task in tasks {
                if let Some(level) = task.complexity
                    && completion_hold_complexity_rank(level).is_some_and(|r| r >= rank)
                    && let Some(found) = hold(
                        CompletionHoldField::ComplexityAtLeast,
                        floor.as_str().into(),
                        level.as_str().into(),
                        Some(task),
                    )
                {
                    return Ok(Some(found));
                }
            }
        }
        for task in tasks {
            if rule.types.contains(&task.task_type)
                && let Some(found) = hold(
                    CompletionHoldField::Types,
                    task.task_type.to_string(),
                    task.task_type.to_string(),
                    Some(task),
                )
            {
                return Ok(Some(found));
            }
        }
        for task in tasks {
            for tag in task
                .tags
                .iter()
                .filter_map(|tag| normalize_instruction_tag(tag))
                .filter(|tag| rule.tags.contains(tag))
            {
                if let Some(found) = hold(CompletionHoldField::Tags, tag.clone(), tag, Some(task)) {
                    return Ok(Some(found));
                }
            }
        }
    }
    Ok(None)
}

/// The files a pull request from `candidate` into `base` changes: the diff
/// from their merge base, as the forge shows it. `base` is read as the
/// remote-tracking branch, else the local one (`base_sync = local`).
pub(crate) fn pull_request_changed_paths(
    checkout: &Checkout<'_>,
    base: Option<&str>,
    base_sync_local: bool,
    candidate: Option<&str>,
) -> ChangedPaths {
    let Some(candidate) = candidate.filter(|sha| !sha.trim().is_empty()) else {
        return ChangedPaths::Unreadable("no published head is pinned".to_string());
    };
    let Some(base) = base.map(str::trim).filter(|base| !base.is_empty()) else {
        return ChangedPaths::Unreadable("no base branch is pinned".to_string());
    };
    let branch = base.strip_prefix("origin/").unwrap_or(base);
    let mut refs = Vec::new();
    if !base_sync_local {
        refs.push(format!("refs/remotes/origin/{branch}"));
    }
    refs.push(format!("refs/heads/{branch}"));
    let resolved = refs
        .into_iter()
        .find(|reference| checkout.revision(reference).is_ok());
    let Some(base_ref) = resolved else {
        return ChangedPaths::Unreadable(format!("base '{branch}' does not resolve"));
    };
    match checkout.changed_paths(&base_ref, candidate) {
        Ok(paths) => ChangedPaths::Read(paths),
        Err(error) => ChangedPaths::Unreadable(error.to_string()),
    }
}

/// The files a candidate commit changes against the base commit it was
/// built on: the merge-base diff between the two pinned revisions. This is
/// the local-delivery analogue of [`pull_request_changed_paths`], for a
/// candidate a handoff pins by commit rather than by branch.
pub(in crate::executor::automation::vcs) fn candidate_commit_changed_paths(
    checkout: &Checkout<'_>,
    base_commit: &str,
    candidate_commit: &str,
) -> ChangedPaths {
    let base_commit = base_commit.trim();
    let candidate_commit = candidate_commit.trim();
    if candidate_commit.is_empty() {
        return ChangedPaths::Unreadable("no candidate commit is pinned".to_string());
    }
    if base_commit.is_empty() {
        return ChangedPaths::Unreadable("no base commit is pinned".to_string());
    }
    match checkout.changed_paths(base_commit, candidate_commit) {
        Ok(paths) => ChangedPaths::Read(paths),
        Err(error) => ChangedPaths::Unreadable(error.to_string()),
    }
}

/// Record `hold` on every task of the bundle: a comment and a
/// `completion_held` history entry carrying the hold. A task whose current
/// hold already records the same match for the same run is left as is, so a
/// re-run of the completion step does not repeat it.
pub(crate) fn record_completion_hold<H: RunLifecycle + ?Sized>(
    host: &H,
    task_ids: &[String],
    hold: &CompletionHold,
) -> Result<(), OrbitError> {
    for task_id in task_ids {
        let Some((comment, entry)) = completion_hold_record(host, task_id, hold)? else {
            continue;
        };
        host.apply_task_automation_update(
            task_id,
            TaskAutomationUpdate {
                append_comments: vec![comment],
                append_history: vec![entry],
                ..TaskAutomationUpdate::default()
            },
        )?;
    }
    Ok(())
}

/// [ORB-24233] [`record_completion_hold`] for the task of a live owner
/// landing. The landing holds the claim in its handed-off phase, which refuses
/// an unscoped task write, so the hold is recorded through that claim.
pub(crate) fn record_landing_completion_hold<H: RunLifecycle + ReviewGate + ?Sized>(
    host: &H,
    handoff_id: &str,
    task_id: &str,
    hold: &CompletionHold,
) -> Result<(), OrbitError> {
    let Some((comment, entry)) = completion_hold_record(host, task_id, hold)? else {
        return Ok(());
    };
    host.record_handoff_landing_completion_hold(handoff_id, &entry, &comment.message)
}

/// The comment and `completion_held` history entry that record `hold` on
/// `task_id`, normalized for single-task ownership.
pub(crate) fn completion_hold_entry_and_comment(
    task_id: &str,
    hold: &CompletionHold,
) -> (CompletionHold, TaskComment, TaskHistoryEntry) {
    let mut record = hold.clone();
    if record.matched_task_id.as_deref() == Some(task_id) {
        record.matched_task_id = None;
    }
    let summary = record.summary();
    let now = chrono::Utc::now();
    let comment = TaskComment {
        actor: None,
        at: now,
        by: "system".to_string(),
        message: format!(
            "held for review by rule {}; a person has to review it. The match is \
             in the task's completion_hold field.",
            record.rule
        ),
        operation_id: None,
    };
    let entry = TaskHistoryEntry::new(now, "system", COMPLETION_HELD_EVENT)
        .with_note(Some(summary))
        .with_decision(Some(orbit_types::task::TaskDecision::CompletionHeld(
            record.clone(),
        )));
    (record, comment, entry)
}

/// Re-evaluate an unresolved completion hold carried across a managed
/// `source_repair` readmission against the actual published candidate and
/// current `completion.hold` rules.
///
/// `None` drops the hold, and needs changed files that were read. A hold that
/// a rule matches, or that records missing rules or unreadable `paths`, carries
/// `run_id`. Otherwise unread files return `prior_hold` as it was, with its
/// earlier run id: an approval is bound to the head it names, not to that id,
/// so it releases no new head.
pub(crate) fn reassess_source_repair_completion_hold(
    rules: &[CompletionHoldRule],
    task: &Task,
    changed: &ChangedPaths,
    run_id: &str,
    prior_hold: &CompletionHold,
) -> Result<Option<CompletionHold>, OrbitError> {
    if rules.is_empty() {
        return Ok(Some(CompletionHold {
            rule: prior_hold.rule.clone(),
            field: prior_hold.field,
            pattern: prior_hold.pattern.clone(),
            matched: format!(
                "unverified across source_repair: no completion.hold rules loaded (prior match: {})",
                prior_hold.matched
            ),
            matched_task_id: None,
            run_id: run_id.to_string(),
        }));
    }
    if let Some(mut evaluated) =
        evaluate_completion_hold(rules, std::slice::from_ref(task), changed, run_id)?
    {
        if evaluated.matched_task_id.as_deref() == Some(task.id.as_str()) {
            evaluated.matched_task_id = None;
        }
        return Ok(Some(evaluated));
    }
    if let ChangedPaths::Unreadable(reason) = changed
        && prior_hold.field == CompletionHoldField::Paths
    {
        return Ok(Some(CompletionHold {
            rule: prior_hold.rule.clone(),
            field: CompletionHoldField::Paths,
            pattern: prior_hold.pattern.clone(),
            matched: format!("changed files unreadable ({reason})"),
            matched_task_id: None,
            run_id: run_id.to_string(),
        }));
    }
    // No match drops the hold only as an answer about files that were read.
    Ok((!matches!(changed, ChangedPaths::Read(_))).then(|| prior_hold.clone()))
}

/// The base commit this run's sync fetched and pinned. A base branch name, and
/// the local or tracking ref behind it, is never one.
pub(super) fn pinned_base_commit(input: &Value) -> Option<String> {
    if input_string_field(input, "base_sync").as_deref() == Some("local") {
        return None;
    }
    input_string_field(input, "base_sha").filter(|sha| is_sha1_commit_id(sha))
}

fn source_repair_review_prior_hold(history: &[TaskHistoryEntry]) -> Option<CompletionHold> {
    let (readmit_index, _) = history.iter().enumerate().rev().find(|(_, entry)| {
        entry.event == SOURCE_REPAIR_READMITTED && entry.to_status == Some(TaskStatus::InProgress)
    })?;
    let left_review_after_promote = history[readmit_index + 1..]
        .iter()
        .any(|entry| matches!(entry.to_status, Some(s) if s != TaskStatus::Review));
    if left_review_after_promote {
        return None;
    }
    pending_source_repair_completion_hold(TaskStatus::InProgress, &history[..=readmit_index])
        .cloned()
}

/// Record a durable pending completion-hold gate for the exact verified
/// `pinned_local_sha` right BEFORE a before-landing reviewer fix push
/// (`landing_push`) moves a held repair PR head, closing the crash/store-failure
/// window between publication and hold reassessment.
pub fn prepare_landing_push_completion_hold_for_head<H: RunLifecycle + HostEnvironment + ?Sized>(
    host: &H,
    input: &Value,
    pinned_local_sha: &str,
) -> Result<(), OrbitError> {
    if host.worker_claim().is_some() {
        return Ok(());
    }
    let (Some(lease), Some(pr_number)) = (
        input_string_field(input, "lease_remote_sha"),
        input_string_field(input, "pr_number"),
    ) else {
        return Ok(());
    };
    let has_tasks = input
        .get("completed_task_ids")
        .and_then(Value::as_array)
        .is_some_and(|ids| !ids.is_empty());
    if !has_tasks {
        return Ok(());
    }
    if let Some(expected) = input_string_field(input, "expected_local_sha")
        && expected != pinned_local_sha
    {
        return Err(OrbitError::Execution(format!(
            "landing_push: pinned head {pinned_local_sha} disagrees with expected_local_sha {expected}"
        )));
    }
    if pinned_local_sha == lease {
        return Ok(());
    }
    let context = load_handoff_context(host, input, "git_push")?;
    let settings = host.run_settings();
    if !is_contained_in(
        &settings.execution.delivery,
        &context.workspace_path,
        &lease,
        pinned_local_sha,
    )
    .unwrap_or(false)
    {
        return Ok(());
    }
    if let Some(primary) = context.tasks.iter().map(|task| task.id.as_str()).min() {
        pr_auto_fix_pushes(&host.get_task_history(primary)?, &pr_number)?;
    }
    let run_id = input_string_field(input, "run_id").unwrap_or_else(|| context.batch_id.clone());
    for task in &context.tasks {
        if task.status != TaskStatus::Review {
            continue;
        }
        let history = host.get_task_history(&task.id)?;
        let Some(prior_hold) = source_repair_review_prior_hold(&history) else {
            continue;
        };
        if completion_hold_gate_settled(&history, &run_id, &pr_number, &lease, pinned_local_sha)
            || has_pending_completion_hold_gate(
                &history,
                &run_id,
                &pr_number,
                &lease,
                pinned_local_sha,
            )
        {
            continue;
        }
        let pending_hold = CompletionHold {
            rule: prior_hold.rule.clone(),
            field: prior_hold.field,
            pattern: prior_hold.pattern.clone(),
            matched: format!(
                "pending reassessment for reviewer publication {pinned_local_sha} (prior match: {})",
                prior_hold.matched
            ),
            matched_task_id: None,
            run_id: run_id.clone(),
        };
        let gate = CompletionHoldPublicationGate {
            run_id: run_id.clone(),
            pr_number: pr_number.clone(),
            from_head_sha: lease.clone(),
            to_head_sha: pinned_local_sha.to_string(),
            hold: pending_hold,
        };
        let entry =
            TaskHistoryEntry::new(chrono::Utc::now(), "system", COMPLETION_HOLD_PENDING_EVENT)
                .with_note(Some(format!(
                    "pending completion hold across reviewer publication {lease} -> \
                     {pinned_local_sha} (PR #{pr_number}, run {run_id})"
                )))
                .with_decision(Some(TaskDecision::CompletionHoldPending(gate)));
        host.apply_task_automation_update(
            &task.id,
            TaskAutomationUpdate {
                append_history: vec![entry],
                ..TaskAutomationUpdate::default()
            },
        )?;
    }
    Ok(())
}

/// Reconcile `completion.hold` after a before-landing reviewer fix push
/// (`landing_push`) on a `source_repair` run against verified publication
/// evidence (`pr_auto_fix_pushed`).
pub(crate) fn reassess_landing_push_completion_hold<H: RunLifecycle + HostEnvironment + ?Sized>(
    host: &H,
    input: &Value,
    output: &Value,
) -> Result<(), OrbitError> {
    if host.worker_claim().is_some() {
        return Ok(());
    }
    let (Some(lease), Some(pr_number)) = (
        input_string_field(input, "lease_remote_sha"),
        input_string_field(input, "pr_number"),
    ) else {
        return Ok(());
    };
    let Some(local_sha) = output.get("local_sha").and_then(Value::as_str) else {
        return Ok(());
    };
    if let Some(expected) = input_string_field(input, "expected_local_sha")
        && expected != local_sha
    {
        return Err(OrbitError::Execution(format!(
            "landing_push completion-hold reconciliation refused: published head {local_sha} \
             disagrees with expected_local_sha {expected}"
        )));
    }
    if local_sha == lease {
        return Ok(());
    }
    let has_tasks = input
        .get("completed_task_ids")
        .and_then(Value::as_array)
        .is_some_and(|ids| !ids.is_empty());
    if !has_tasks {
        return Ok(());
    }
    let context = load_handoff_context(host, input, "git_push")?;
    let run_id = input_string_field(input, "run_id").unwrap_or_else(|| context.batch_id.clone());
    let Some(primary_task) = context.tasks.iter().map(|task| task.id.as_str()).min() else {
        return Ok(());
    };
    let expected_push = PrAutoFixPush {
        pr_number: pr_number.clone(),
        from_head_sha: lease.clone(),
        to_head_sha: local_sha.to_string(),
        blocker: PrAutoFixBlocker::LandingReview,
        run_id: run_id.clone(),
    };
    let primary_history = host.get_task_history(primary_task)?;
    if !pr_auto_fix_pushes(&primary_history, &pr_number)?.contains(&expected_push) {
        return Err(OrbitError::Execution(format!(
            "landing_push completion-hold reconciliation requires verified publication evidence \
             for PR #{pr_number} ({lease} -> {local_sha}, run {run_id})"
        )));
    }
    // Without the pinned base nothing says which files the pushed head
    // changes, so the pending gate or prior hold stays as it is.
    let Some(base_sha) = pinned_base_commit(input) else {
        return Ok(());
    };
    let settings = host.run_settings();
    let checkout = Checkout::local(&settings.execution.delivery, &context.workspace_path);
    let changed = candidate_commit_changed_paths(&checkout, &base_sha, local_sha);
    for task in &context.tasks {
        if task.status != TaskStatus::Review {
            continue;
        }
        let history = host.get_task_history(&task.id)?;
        if completion_hold_gate_settled(&history, &run_id, &pr_number, &lease, local_sha) {
            continue;
        }
        let prior_hold = source_repair_review_prior_hold(&history).or_else(|| {
            has_pending_completion_hold_gate(&history, &run_id, &pr_number, &lease, local_sha)
                .then(|| current_completion_hold(task.status, &history).cloned())
                .flatten()
        });
        let Some(prior_hold) = prior_hold else {
            continue;
        };
        if let Some(evaluated) = reassess_source_repair_completion_hold(
            &settings.completion_hold_rules,
            task,
            &changed,
            &run_id,
            &prior_hold,
        )? {
            record_completion_hold(host, std::slice::from_ref(&task.id), &evaluated)?;
        } else if current_completion_hold(task.status, &history).is_some() {
            let entry = TaskHistoryEntry::new(
                chrono::Utc::now(),
                "system",
                COMPLETION_HOLD_RECONCILED_EVENT,
            )
            .with_note(Some(format!(
                "reconciled completion hold for verified reviewer publication {local_sha} \
                 (PR #{pr_number}, run {run_id}): no rule matched"
            )))
            .with_decision(Some(TaskDecision::CompletionHoldReconciled {
                run_id: run_id.clone(),
                pr_number: pr_number.clone(),
                head_sha: local_sha.to_string(),
                provenance: CompletionHoldReconciliationProvenance::VerifiedPublication,
                reconciled_by: None,
            }));
            host.apply_task_automation_update(
                &task.id,
                TaskAutomationUpdate {
                    append_history: vec![entry],
                    ..TaskAutomationUpdate::default()
                },
            )?;
        }
    }
    Ok(())
}

/// The comment and `completion_held` history entry that record `hold` on
/// `task_id`, or `None` when the task's current hold already records the same
/// match for the same run.
fn completion_hold_record<H: RunLifecycle + ?Sized>(
    host: &H,
    task_id: &str,
    hold: &CompletionHold,
) -> Result<Option<(TaskComment, TaskHistoryEntry)>, OrbitError> {
    let (record, comment, entry) = completion_hold_entry_and_comment(task_id, hold);
    let task = host.get_task(task_id)?;
    let history = host.get_task_history(task_id)?;
    if current_completion_hold(task.status, &history) == Some(&record) {
        return Ok(None);
    }
    Ok(Some((comment, entry)))
}

/// Evaluate completion holds for an exact candidate, retaining unreadable-path holds.
pub fn candidate_completion_hold(
    process_env: &dyn VcsEnvironment,
    rules: &[orbit_types::workflow::CompletionHoldRule],
    task: &orbit_types::task::Task,
    workspace: &std::path::Path,
    base: &str,
    candidate: &str,
    run_id: &str,
) -> Result<Option<orbit_types::workflow::CompletionHold>, orbit_common::OrbitError> {
    let checkout = Checkout::local(process_env, workspace);
    let changed = pull_request_changed_paths(&checkout, Some(base), false, Some(candidate));
    evaluate_completion_hold(rules, std::slice::from_ref(task), &changed, run_id)
}

/// Fetch the merged pull request commits into `workspace` outside any task
/// write lock so [`merged_pull_completion_hold_local`] can evaluate the diff
/// with zero network I/O under the lock.
pub fn fetch_merged_pull_for_completion_hold(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    merged: &MergedPullDiff<'_>,
) -> Result<(), String> {
    fetch_merged_pull(
        process_env,
        workspace,
        merged.base_branch,
        merged.head_sha,
        merged.head_branch,
        merged.pull_request,
    )
    .map_err(|error| error.to_string())
}

/// Evaluate completion holds on a merged pull request using only local git
/// objects and a `fetch_outcome` acquired outside the task write lock.
/// Never performs network I/O; missing or failed fetch evidence fails closed.
pub fn merged_pull_completion_hold_local(
    process_env: &dyn VcsEnvironment,
    rules: &[CompletionHoldRule],
    task: &Task,
    workspace: &Path,
    merged: &MergedPullDiff<'_>,
    fetch_outcome: Option<&Result<(), String>>,
    run_id: &str,
) -> Result<Option<CompletionHold>, OrbitError> {
    let tasks = std::slice::from_ref(task);
    if let Some(hold) = evaluate_completion_hold(rules, tasks, &ChangedPaths::NoDiff, run_id)? {
        return Ok(Some(hold));
    }
    if rules.iter().all(|rule| rule.paths.is_empty()) {
        return Ok(None);
    }
    let checkout = Checkout::local(process_env, workspace);
    let changed = match fetch_outcome {
        None => ChangedPaths::Unreadable(
            "merged pull diff was not fetched outside the task lock".to_string(),
        ),
        Some(Err(reason)) => ChangedPaths::Unreadable(reason.clone()),
        Some(Ok(())) if merged.merge_commit == merged.head_sha => {
            ChangedPaths::Unreadable("the base was moved forward to the head".to_string())
        }
        Some(Ok(())) => candidate_commit_changed_paths(
            &checkout,
            &format!("{}^", merged.merge_commit),
            merged.head_sha,
        ),
    };
    evaluate_completion_hold(rules, std::slice::from_ref(task), &changed, run_id)
}

/// Evaluate completion holds on a merged pull request no run published, so
/// no base commit was pinned for it: the base is the merge commit's first
/// parent. A base moved forward to the head leaves no such commit, and a
/// `paths` rule holds on the unread diff.
pub fn merged_pull_completion_hold(
    process_env: &dyn VcsEnvironment,
    rules: &[CompletionHoldRule],
    task: &Task,
    workspace: &Path,
    merged: &MergedPullDiff<'_>,
    run_id: &str,
) -> Result<Option<CompletionHold>, OrbitError> {
    let tasks = std::slice::from_ref(task);
    if let Some(hold) = evaluate_completion_hold(rules, tasks, &ChangedPaths::NoDiff, run_id)? {
        return Ok(Some(hold));
    }
    if rules.iter().all(|rule| rule.paths.is_empty()) {
        return Ok(None);
    }
    let fetched = fetch_merged_pull_for_completion_hold(process_env, workspace, merged);
    merged_pull_completion_hold_local(
        process_env,
        rules,
        task,
        workspace,
        merged,
        Some(&fetched),
        run_id,
    )
}

/// Evaluate completion holds against the base commit a published candidate
/// was built on. The current base may already include the merged candidate.
pub fn candidate_commit_completion_hold(
    process_env: &dyn VcsEnvironment,
    rules: &[CompletionHoldRule],
    task: &Task,
    workspace: &Path,
    base_commit: &str,
    candidate_commit: &str,
    run_id: &str,
) -> Result<Option<CompletionHold>, OrbitError> {
    let checkout = Checkout::local(process_env, workspace);
    let changed = candidate_commit_changed_paths(&checkout, base_commit, candidate_commit);
    let evaluated = evaluate_completion_hold(rules, std::slice::from_ref(task), &changed, run_id)?;
    // An unread diff is no "no match", also when no rule reads paths.
    Ok(evaluated.or_else(|| match &changed {
        ChangedPaths::Unreadable(reason) if !rules.is_empty() => Some(CompletionHold {
            rule: rules[0].label(0),
            field: CompletionHoldField::Paths,
            pattern: String::new(),
            matched: format!("changed files unreadable ({reason})"),
            matched_task_id: None,
            run_id: run_id.to_string(),
        }),
        _ => None,
    }))
}

/// Recheck every rule against a pinned owner publication after a dashboard approval.
pub fn approved_candidate_hold(
    env: &dyn VcsEnvironment,
    rules: &[CompletionHoldRule],
    task: &Task,
    workspace: &Path,
    base: &str,
    head: &str,
    approved: &CompletionHold,
) -> Result<Option<CompletionHold>, OrbitError> {
    let changed = candidate_commit_changed_paths(&Checkout::local(env, workspace), base, head);
    remaining_hold(rules, task, &changed, &approved.run_id, Some(approved))
}
