use chrono::Utc;
use orbit_common::OrbitError;
use orbit_types::task::TaskComment;
use orbit_types::workflow::{
    EngineDeterministicAction, ForgeUnavailableHold, PR_AUTO_FIX_PUSHED_EVENT, PrAutoFixBlocker,
    PrAutoFixPush, has_pending_completion_hold_gate, pr_auto_fix_pushes,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

use super::claim::carry_to_durable_ref;
use crate::context::{
    HostEnvironment, ReviewGate, RunLifecycle, TaskAutomationUpdate, VcsEnvironment,
};
use crate::executor::automation::input::{
    canonicalize_existing_dir, input_string_field, required_job_run_id,
};
use crate::executor::automation::vcs::commit::final_recovery_publication_lease;
use crate::executor::automation::vcs::commit::handoff::{
    FAILED_HANDOFF_ACTOR, FailedHandoffPhase, HandoffContext, comment_already_recorded,
    completed_task_ids_from_input, ensure_executing_run_not_terminal, executing_git_run,
    forge_hold_operation_id, load_handoff_context, record_failed_handoff,
};
use crate::executor::automation::vcs::git::{
    self, GitTimeoutBudget, GitTimeoutBudgetGuard, RemoteBranchProbe, direct_remote_target,
    fetch_remote_base, git_output, git_success, normalize_base_branch, pre_push_remote_branch,
    verify_direct_remote_target,
};
use crate::executor::automation::vcs::operations;
use crate::executor::automation::vcs::pr::{PrMergeState, classify_pr_state, read_pr_status};
use crate::executor::automation::vcs::worktree::Checkout;
use crate::executor::automation::vcs::worktree::merge_remote_head_into_base;
use crate::executor::automation::vcs::worktree::resolve_shared_worktree_path;

/// Marker a before-landing repair uses once its pull request merged at the
/// leased head. The failure handoff reads it; it is not a new blocker kind.
const REVIEW_REPAIR_AFTER_MERGE: &str = orbit_types::workflow::REVIEW_REPAIR_AFTER_MERGE_MARKER;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum PushDecision {
    Missing,
    Current,
    FastForward,
    RemoteAhead,
    Diverged,
}

/// Where the repair was pushed, or why neither ref accepted it.
enum PreservedRepair {
    Ref(String),
    Unpushed(String),
}

/// Callback invoked only after remote lease and local candidate verification
/// succeed, right before the push writer publishes the pinned commit.
pub type BeforePushHook<'a> = &'a dyn Fn(&str) -> Result<(), OrbitError>;

/// A before-landing reviewer push (`landing_push`), bound onto the PR's
/// host-recorded published-head chain so completion conflict recovery and
/// repair adoption authenticate the post-review head.
struct LandingPublication {
    primary_task: String,
    run_id: String,
    pr_number: String,
    lease: String,
}

impl LandingPublication {
    fn from_input(context: &HandoffContext, input: &Value) -> Option<Self> {
        Some(Self {
            primary_task: context.tasks.iter().map(|task| task.id.clone()).min()?,
            run_id: input_string_field(input, "run_id").unwrap_or_else(|| context.batch_id.clone()),
            pr_number: input_string_field(input, "pr_number")?,
            lease: input_string_field(input, "lease_remote_sha")?,
        })
    }

    /// Refuse before the push when the chain it would extend cannot be read:
    /// a head published past that chain could not be recorded.
    fn require_readable_ledger<H: RunLifecycle + ?Sized>(
        &self,
        host: &H,
    ) -> Result<(), OrbitError> {
        if host.worker_claim().is_none() {
            pr_auto_fix_pushes(&host.get_task_history(&self.primary_task)?, &self.pr_number)?;
        }
        Ok(())
    }

    fn record<H: RunLifecycle + ?Sized>(&self, host: &H, output: &Value) -> Result<(), OrbitError> {
        if output.get("decision").and_then(Value::as_str) == Some("reused_current") {
            return Ok(());
        }
        let Some(local_sha) = output.get("local_sha").and_then(Value::as_str) else {
            return Ok(());
        };
        record_published_pr_head(
            host,
            &self.primary_task,
            &self.run_id,
            &self.pr_number,
            &self.lease,
            local_sha,
            PrAutoFixBlocker::LandingReview,
        )
    }
}

/// Delete the published `branch` once its pull request merged. Best effort: a
/// repository that deletes merged branches itself has already removed it.
pub(in crate::executor::automation::vcs) fn delete_merged_branch(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    branch: &str,
) {
    let _ = git::git_command_success(
        process_env,
        workspace,
        &["push", "origin", "--delete", branch],
    );
}

/// Publish candidate changes while preserving the remote head and push evidence.
pub fn push_batch_changes<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    input: &Value,
) -> Result<Value, OrbitError> {
    push_batch_changes_with_prepare(host, input, None)
}

/// [`push_batch_changes`] with an optional pre-write hook invoked only after
/// the remote lease and local candidate are verified, right before the push
/// writer publishes `pinned_local_sha`.
pub fn push_batch_changes_with_prepare<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    input: &Value,
    before_write: Option<BeforePushHook<'_>>,
) -> Result<Value, OrbitError> {
    let handoff = input
        .get("completed_task_ids")
        .and_then(Value::as_array)
        .is_some_and(|ids| !ids.is_empty())
        .then(|| load_handoff_context(host, input, "git_push"))
        .transpose()?;
    let workspace_path = match handoff.as_ref() {
        Some(context) => context.workspace_path.clone(),
        None => {
            if let Some(run_id) = input_string_field(input, "run_id") {
                ensure_executing_run_not_terminal(host, &run_id, "git_push")?;
            }
            resolve_workspace_path(host, input)?
        }
    };

    let executing = executing_git_run(host, input)?;
    let fallback = operations::HostWriter::new(host);
    let writer = host.git_writer(executing.as_deref())?.unwrap_or(&fallback);
    let landing = handoff
        .as_ref()
        .and_then(|context| LandingPublication::from_input(context, input));
    let pushed = match &landing {
        Some(landing) => landing.require_readable_ledger(host),
        None => Ok(()),
    }
    .and_then(|()| {
        push_with_writer(
            host,
            input,
            &workspace_path,
            writer,
            executing.as_deref(),
            before_write,
        )
    });
    match pushed {
        Ok(output) => {
            if let Some(landing) = &landing {
                landing.record(host, &output)?;
            }
            Ok(output)
        }
        Err(error) => {
            if let Some(context) = handoff.as_ref() {
                match error.forge_push_hold() {
                    Some(failure) => record_forge_hold(host, context, &failure.hold)?,
                    None => record_failed_handoff(
                        host,
                        context,
                        input,
                        FailedHandoffPhase::Push,
                        &error,
                    )?,
                }
            }
            Err(error)
        }
    }
}

/// Record a head this run published on the pull request.
pub(in crate::executor::automation::vcs) fn record_published_pr_head<H: RunLifecycle + ?Sized>(
    host: &H,
    task_id: &str,
    run_id: &str,
    pr_number: &str,
    from_head_sha: &str,
    to_head_sha: &str,
    blocker: PrAutoFixBlocker,
) -> Result<(), OrbitError> {
    if from_head_sha == to_head_sha || host.worker_claim().is_some() {
        return Ok(());
    }
    let push = PrAutoFixPush {
        pr_number: pr_number.to_string(),
        from_head_sha: from_head_sha.to_string(),
        to_head_sha: to_head_sha.to_string(),
        blocker,
        run_id: run_id.to_string(),
    };
    if pr_auto_fix_pushes(&host.get_task_history(task_id)?, pr_number)?.contains(&push) {
        return Ok(());
    }
    let note = serde_json::to_string(&push).map_err(|error| {
        OrbitError::Execution(format!("auto_fix: published head not recorded: {error}"))
    })?;
    host.apply_task_automation_update(
        task_id,
        TaskAutomationUpdate {
            append_history: vec![
                orbit_types::task::TaskHistoryEntry::new(
                    Utc::now(),
                    "system",
                    PR_AUTO_FIX_PUSHED_EVENT,
                )
                .with_note(Some(note)),
            ],
            ..TaskAutomationUpdate::default()
        },
    )
}

/// Tell the task's readers once per batch that its push is held for the
/// forge [ORB-14617]. The failed-handoff comment would ask for a manual
/// reconcile that nothing here needs.
fn record_forge_hold<H: RunLifecycle + ?Sized>(
    host: &H,
    context: &HandoffContext,
    hold: &ForgeUnavailableHold,
) -> Result<(), OrbitError> {
    let header = format!("push held: forge unavailable [run={}]", context.batch_id);
    // [ORB-14634] A claimed leaf already retried inside its window; its
    // claim's release, not the clock, decides what happens next.
    let next = if host.worker_claim().is_some() {
        "The candidate, its worktree and its review are kept on this host; the leaf retried \
         the push for as long as its claim's retry window allowed and now releases the claim, \
         naming the head it kept."
    } else {
        "The candidate, its worktree and its review are kept; the clock resumes the held run, \
         which pushes the same head and continues to the pull request without implementing or \
         reviewing again."
    };
    let message = format!(
        "{header}\n\nThe forge refused the push of {} to {} {} times over {} s for a \
         server-side reason, so the run holds at this step instead of failing. {next}\n\nLast \
         refusal:\n{}",
        hold.head_sha,
        hold.target_ref,
        hold.attempts,
        hold.waited_ms / 1000,
        hold.diagnostic,
    );
    let operation_id = forge_hold_operation_id(&context.batch_id);
    for task in &context.tasks {
        if comment_already_recorded(&host.get_task_comments(&task.id)?, &operation_id, &header) {
            continue;
        }
        host.apply_task_automation_update(
            &task.id,
            TaskAutomationUpdate {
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

pub(in crate::executor::automation::vcs) fn push_batch_changes_inner<
    H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized,
>(
    host: &H,
    input: &Value,
    workspace_path: &Path,
) -> Result<Value, OrbitError> {
    let executing = executing_git_run(host, input)?;
    let fallback = operations::HostWriter::new(host);
    let writer = host.git_writer(executing.as_deref())?.unwrap_or(&fallback);
    push_with_writer(
        host,
        input,
        workspace_path,
        writer,
        executing.as_deref(),
        None,
    )
}

fn push_with_writer<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    input: &Value,
    workspace_path: &Path,
    writer: &dyn git::Writer,
    executing: Option<&str>,
    before_write: Option<BeforePushHook<'_>>,
) -> Result<Value, OrbitError> {
    let _timeout_budget = GitTimeoutBudgetGuard::install(GitTimeoutBudget::from_input(input)?);
    let branch = input_string_field(input, "branch")
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| {
            git_output(
                &host.run_settings().execution.delivery,
                workspace_path,
                &["rev-parse", "--abbrev-ref", "HEAD"],
            )
            .unwrap_or_else(|_| "HEAD".to_string())
            .trim()
            .to_string()
        });
    if branch == "HEAD" {
        return Err(OrbitError::Execution(
            "push_batch_changes: workspace is in detached HEAD state".to_string(),
        ));
    }

    let push_url = git::ensure_origin_publishes_elsewhere(
        &host.run_settings().execution.delivery,
        workspace_path,
        &branch,
    )?;

    let settings = host.run_settings();
    let fallback = git::LocalReader::for_run(&settings);
    let repository = Checkout::new(host.git_reader().unwrap_or(&fallback), workspace_path);
    let local_sha = repository.revision(&branch)?;
    let expected_local = input_string_field(input, "expected_local_sha");
    if let Some(expected) = &expected_local
        && expected != &local_sha
    {
        return Err(OrbitError::Execution(format!(
            "push: local branch '{branch}' moved from validated head {expected} to {local_sha}"
        )));
    }
    let probe = pre_push_remote_branch(
        &host.run_settings().execution.delivery,
        workspace_path,
        &branch,
        &push_url,
    )?;
    let remote_sha = &probe.sha;
    let repair_admission = super::resume::publication_admission(host, input)?;
    let repair_lease = repair_admission
        .as_ref()
        .map(|admission| super::resume::publication_lease(host, input, admission))
        .transpose()?;
    if let Some(admission) = &repair_admission {
        let binding = admission;
        let pr = read_pr_status(host, workspace_path, &binding.pull_request)?;
        if branch != binding.branch
            || git_output(
                &host.run_settings().execution.delivery,
                workspace_path,
                &["config", "--get", "remote.origin.url"],
            )? != binding.remote_url
            || !matches!(
                remote_sha.as_deref(),
                Some(sha) if Some(sha) == repair_lease.as_deref() || sha == local_sha
            )
            || !super::resume::exact_open_pr(
                binding,
                &pr,
                remote_sha.as_deref().unwrap_or_default(),
            )
        {
            return Err(OrbitError::Execution(
                "push_lease_lost: source repair PR or published branch changed; no replacement \
                 publication is authorized"
                    .into(),
            ));
        }
        // Pin the actual write as well as the observation: another publisher
        // racing this probe must lose the ordinary push's exact lease below.
    }
    // [ORB-14849] A before-landing reviewer's fix goes onto the published
    // head it reviewed and nowhere else: a branch that moved since loses the
    // lease, and the push itself is conditional on that head.
    let lease = input_string_field(input, "lease_remote_sha");
    if let Some(lease) = &lease {
        // The forge may retain the branch after merging at the reviewed head.
        // Check the merge before pushing even when the branch still matches.
        if let Some(outcome) =
            review_repair_after_merge(host, input, workspace_path, &branch, lease, &local_sha)?
        {
            return Err(outcome);
        }
        if remote_sha.as_deref() != Some(lease.as_str())
            && !verified_landing_push_replay(
                host,
                input,
                workspace_path,
                lease,
                &local_sha,
                remote_sha.as_deref(),
            )?
        {
            if is_ambiguous_pending_landing_push(
                host,
                input,
                workspace_path,
                lease,
                &local_sha,
                remote_sha.as_deref(),
            )? {
                return Err(OrbitError::Execution(format!(
                    "push_lease_lost: ambiguous_landing_publication: 'origin/{branch}' is \
                     already at {local_sha} matching a pending completion-hold gate for lease \
                     {lease}, but no pr_auto_fix_pushed receipt was recorded; authorship is \
                     unproven, so no duplicate push or attribution is written and the pending \
                     gate stays active until reconciled explicitly via source_repair recover \
                     with reconcile_observed_head and disposition"
                )));
            }
            return Err(OrbitError::Execution(format!(
                "push_lease_lost: 'origin/{branch}' is at {}, not the published head {lease} the \
             review settled on; the reviewer fix is not pushed",
                remote_sha.as_deref().unwrap_or("<missing>")
            )));
        }
    }
    // A claimed leaf that adopted a published candidate's branch holds a lease
    // on exactly that head, whatever else the run observed. The read is
    // lenient: a run checkpointed before the step named the field has none,
    // and adopted no branch.
    // A same-run final replay also republishes an authenticated candidate.
    // A repeated no-op sync must not erase its exact published-head lease.
    // This run's own publication supersedes an earlier candidate_resume lease.
    let adopted_head =
        final_recovery_publication_lease(host, input, workspace_path, &branch, &local_sha)?
            .or_else(|| {
                input
                    .get("candidate_resume")
                    .and_then(|resumed| input_string_field(resumed, "reused_head_sha"))
            })
            .or(repair_lease);
    if let Some(adopted) = &adopted_head
        && remote_sha.as_deref() != Some(adopted.as_str())
        && remote_sha.as_deref() != Some(local_sha.as_str())
    {
        return Err(OrbitError::Execution(format!(
            "push_lease_lost: 'origin/{branch}' is {}, not the published head {adopted} the \
             resumed candidate adopted; the branch changed or was deleted since, so it is not \
             overwritten or recreated",
            remote_sha
                .as_deref()
                .map_or_else(|| "missing".to_string(), |sha| format!("at {sha}"))
        )));
    }
    let mut decision = push_decision(
        &host.run_settings().execution.delivery,
        workspace_path,
        &push_url,
        &branch,
        &local_sha,
        remote_sha.as_deref(),
    )?;
    // A local delivery publishes its base after other hosts may have pushed
    // to it. With `integrate_remote` the moved remote is merged into the local
    // base (history only grows, recorded shas stay reachable) and the push
    // then fast-forwards; otherwise it is refused as below.
    let mut local_sha = local_sha;
    let mut integrated_remote = false;
    if input.get("integrate_remote").and_then(Value::as_bool) == Some(true)
        && matches!(decision, PushDecision::RemoteAhead | PushDecision::Diverged)
        && let Some(observed) = remote_sha.as_deref()
    {
        let repo_root = canonicalize_existing_dir(host.run_settings().repo_root()?, "repo_root")?;
        let integration = git::Integration::bind(
            host,
            &settings.execution.delivery,
            EngineDeterministicAction::GitPush,
            executing,
        )?;
        merge_remote_head_into_base(&integration, &repo_root, &branch, observed)?;
        integrated_remote = true;
        local_sha = repository.revision(&branch)?;
        decision = push_decision(
            &host.run_settings().execution.delivery,
            workspace_path,
            &push_url,
            &branch,
            &local_sha,
            remote_sha.as_deref(),
        )?;
    }
    let (label, force_with_lease) = match decision {
        PushDecision::Missing => ("performed_create", false),
        PushDecision::Current => {
            return Ok(push_output(
                "reused_current",
                &branch,
                &local_sha,
                remote_sha.as_deref(),
                false,
                &probe,
            ));
        }
        // [ORB-15351] An adopted branch's fast-forward is leased on the
        // published head too. The guard above fixed the observed remote to it
        // (a fast-forward differs from local), so a branch deleted or rewound
        // since observation is refused, not recreated or moved.
        PushDecision::FastForward => ("performed_fast_forward", adopted_head.is_some()),
        PushDecision::RemoteAhead => {
            return Err(OrbitError::Execution(format!(
                "git_push: remote branch 'origin/{branch}' contains commits not present in local '{branch}'; refusing to overwrite remote-only history"
            )));
        }
        // [ORB-15308] A claimed leaf that resumed a published candidate on
        // its branch replaces exactly that published head, so the
        // candidate's pull request carries the new one. The guard above has
        // already refused any other remote, so the lease below is on it and
        // the ordinary rewrite checkpoint, which a moved base can satisfy
        // against a remote the candidate never contained, is not consulted.
        PushDecision::Diverged if adopted_head.is_some() => ("performed_force_with_lease", true),
        PushDecision::Diverged => {
            validate_rewrite_checkpoint(input, &branch, &local_sha, remote_sha.as_deref())?;
            ("performed_force_with_lease", true)
        }
    };

    let run_id = input_string_field(input, "run_id");
    if let Some(run_id) = run_id.as_deref() {
        ensure_executing_run_not_terminal(host, run_id, "git_push")?;
    }
    if let Some(prepare) = before_write {
        prepare(&local_sha)?;
    }
    let pinned_local_sha = if lease.is_some() {
        Some(local_sha.as_str())
    } else {
        expected_local.as_deref()
    };
    let pushed = writer.push(git::Push {
        workspace: workspace_path,
        branch: &branch,
        expected_local_sha: pinned_local_sha,
        lease: if force_with_lease {
            git::Lease::Expect(remote_sha.as_deref())
        } else if let Some(lease) = &lease {
            git::Lease::Expect(Some(lease))
        } else {
            git::Lease::None
        },
        forge_retry: input.get("forge_retry").filter(|value| !value.is_null()),
        run_id: executing,
    })?;

    let mut output = push_output(
        label,
        &branch,
        &local_sha,
        remote_sha.as_deref(),
        force_with_lease,
        &probe,
    );
    output["integrated_remote"] = json!(integrated_remote);
    // What the transient retries cost, for the run's step record.
    output["push_attempts"] = pushed.attempts;
    output["push_waited_ms"] = pushed.waited_ms;
    Ok(output)
}

fn verified_landing_push_replay<H: RunLifecycle + HostEnvironment + ?Sized>(
    host: &H,
    input: &Value,
    workspace_path: &Path,
    lease: &str,
    local_sha: &str,
    remote_sha: Option<&str>,
) -> Result<bool, OrbitError> {
    if host.worker_claim().is_some() || remote_sha != Some(local_sha) || local_sha == lease {
        return Ok(false);
    }
    let Some(pr_number) = input_string_field(input, "pr_number") else {
        return Ok(false);
    };
    let Some(task_ids) = completed_task_ids_from_input(input) else {
        return Ok(false);
    };
    let Some(primary_task) = task_ids.iter().map(String::as_str).min() else {
        return Ok(false);
    };
    let Some(run_id) =
        input_string_field(input, "run_id").or_else(|| input_string_field(input, "job_run_id"))
    else {
        return Ok(false);
    };
    if !git::is_ancestor(
        &host.run_settings().execution.delivery,
        workspace_path,
        lease,
        local_sha,
    )? {
        return Ok(false);
    }
    let expected_push = PrAutoFixPush {
        pr_number: pr_number.clone(),
        from_head_sha: lease.to_string(),
        to_head_sha: local_sha.to_string(),
        blocker: PrAutoFixBlocker::LandingReview,
        run_id: run_id.clone(),
    };
    let primary_history = host.get_task_history(primary_task)?;
    Ok(pr_auto_fix_pushes(&primary_history, &pr_number)?.contains(&expected_push))
}

/// Whether `origin/<branch>` already sits at `local_sha` (a fast-forward of
/// `lease`) alongside an active/recorded `CompletionHoldPending` gate for this
/// `(run_id, pr_number, lease -> local_sha)` while no authoritative
/// `pr_auto_fix_pushed` receipt exists (e.g., crash or store failure between
/// the remote write and `LandingPublication::record`).
///
/// Write intent plus a matching remote head never proves authorship, so replay
/// must never push again or mint `pr_auto_fix_pushed`; this classifies the
/// fail-closed refusal so the pending gate stays active for explicit operator
/// reconciliation.
fn is_ambiguous_pending_landing_push<H: RunLifecycle + HostEnvironment + ?Sized>(
    host: &H,
    input: &Value,
    workspace_path: &Path,
    lease: &str,
    local_sha: &str,
    remote_sha: Option<&str>,
) -> Result<bool, OrbitError> {
    if host.worker_claim().is_some() || remote_sha != Some(local_sha) || local_sha == lease {
        return Ok(false);
    }
    let Some(pr_number) = input_string_field(input, "pr_number") else {
        return Ok(false);
    };
    let Some(task_ids) = completed_task_ids_from_input(input) else {
        return Ok(false);
    };
    let Some(run_id) =
        input_string_field(input, "run_id").or_else(|| input_string_field(input, "job_run_id"))
    else {
        return Ok(false);
    };
    if !git::is_ancestor(
        &host.run_settings().execution.delivery,
        workspace_path,
        lease,
        local_sha,
    )? {
        return Ok(false);
    }
    for task_id in &task_ids {
        let history = host.get_task_history(task_id)?;
        if has_pending_completion_hold_gate(&history, &run_id, &pr_number, lease, local_sha) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn resolve_workspace_path<H: HostEnvironment + ?Sized>(
    host: &H,
    input: &Value,
) -> Result<PathBuf, OrbitError> {
    match input_string_field(input, "workspace_path") {
        Some(path) => canonicalize_existing_dir(&path, "workspace_path"),
        None => {
            let batch_id = required_job_run_id(input, "git_push")?;
            let repo_root = host.run_settings().repo_root()?.to_owned();
            resolve_shared_worktree_path(
                &host.run_settings().execution.delivery,
                Path::new(&repo_root),
                batch_id,
            )
        }
    }
}

fn push_decision(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    push_url: &str,
    branch: &str,
    local_sha: &str,
    remote_sha: Option<&str>,
) -> Result<PushDecision, OrbitError> {
    let Some(remote_sha) = remote_sha else {
        return Ok(PushDecision::Missing);
    };
    if remote_sha == local_sha {
        return Ok(PushDecision::Current);
    }

    // Fetch the observed head from the publication destination itself:
    // the fetch remote may not hold the object `remote_sha` names. Fetch
    // by the direct target so `insteadOf` is not applied to the resolved
    // push URL a second time [ORB-17686].
    let target = direct_remote_target(push_url);
    verify_direct_remote_target(process_env, workspace_path, push_url, &target)?;
    let mut fetch_args: Vec<String> = target.prefix_args();
    fetch_args.extend([
        "fetch".to_string(),
        "--no-tags".to_string(),
        target.probe_url.clone(),
        format!("refs/heads/{branch}"),
    ]);
    let fetch_refs: Vec<&str> = fetch_args.iter().map(String::as_str).collect();
    git_success(process_env, workspace_path, &fetch_refs)?;
    if git::is_ancestor(process_env, workspace_path, remote_sha, local_sha)? {
        return Ok(PushDecision::FastForward);
    }
    if git::is_ancestor(process_env, workspace_path, local_sha, remote_sha)? {
        return Ok(PushDecision::RemoteAhead);
    }
    Ok(PushDecision::Diverged)
}

fn validate_rewrite_checkpoint(
    input: &Value,
    branch: &str,
    local_sha: &str,
    observed_remote_sha: Option<&str>,
) -> Result<(), OrbitError> {
    // Divergence is safe only with the exact durable pre-rewrite remote SHA.
    let rewritten = input
        .get("rewrite_performed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let head_before = input_string_field(input, "rewrite_head_before");
    let expected_remote_sha = input_string_field(input, "expected_remote_sha");
    let Some(observed_remote_sha) = observed_remote_sha else {
        return Err(OrbitError::Execution(format!(
            "git_push: divergent decision for '{branch}' has no observed remote SHA"
        )));
    };
    if !rewritten
        || head_before.as_deref() == Some(local_sha)
        || expected_remote_sha.as_deref() != Some(observed_remote_sha)
    {
        return Err(OrbitError::Execution(format!(
            "git_push: branch 'origin/{branch}' diverged, but no durable rewrite checkpoint authorizes replacing exact remote SHA '{observed_remote_sha}'"
        )));
    }
    Ok(())
}

/// The unpublished repair on top of `lease`, when the open pull request
/// merged at that lease.
///
/// `Ok(None)` leaves the caller on `push_lease_lost` and preserves nothing:
/// the predicate did not hold, or the pull-request read could not confirm it.
/// A Git timeout is returned, so a stalled fetch is not recorded as a lost
/// lease. `Ok(Some(_))` is the typed failure, after the repair was pushed to
/// the evidence ref or the durable candidate ref.
fn review_repair_after_merge<H: HostEnvironment + ?Sized>(
    host: &H,
    input: &Value,
    workspace_path: &Path,
    branch: &str,
    lease: &str,
    local_sha: &str,
) -> Result<Option<OrbitError>, OrbitError> {
    let Some(pr_number) = input_string_field(input, "pr_number") else {
        return Ok(None);
    };
    let Some(base) = input_string_field(input, "base") else {
        return Ok(None);
    };
    let base = match normalize_base_branch(&base) {
        Ok(base) => base,
        Err(error) => {
            tracing::warn!(
                error = %error,
                "review repair after merge skipped: base branch is not a name"
            );
            return Ok(None);
        }
    };
    let Some(repairs) = repair_commits(
        &host.run_settings().execution.delivery,
        workspace_path,
        lease,
        local_sha,
    )?
    else {
        return Ok(None);
    };
    let merged = match merged_at_lease(host, workspace_path, &pr_number, lease) {
        Ok(Some(merge_commit)) => merge_commit,
        Ok(None) => return Ok(None),
        Err(error) if error.is_timeout() => return Err(error),
        Err(error) => {
            tracing::warn!(
                pr = %pr_number,
                error = %error,
                "review repair after merge skipped: pull request status could not be read"
            );
            return Ok(None);
        }
    };
    if !merge_commit_on_base(
        &host.run_settings().execution.delivery,
        workspace_path,
        &base,
        &merged,
    )? {
        return Ok(None);
    }
    let preserved = preserve_review_repair(host, input, workspace_path, branch, local_sha);
    Ok(Some(OrbitError::Execution(review_repair_message(
        &pr_number, lease, &repairs, local_sha, &base, &preserved,
    ))))
}

/// Commits strictly after `lease` on the way to `local_sha`. `None` when
/// `lease` is not an ancestor, or the range is empty: there is no repair to
/// preserve, and the lost lease stands.
fn repair_commits(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    lease: &str,
    local_sha: &str,
) -> Result<Option<Vec<String>>, OrbitError> {
    if !git::is_ancestor(process_env, workspace_path, lease, local_sha)? {
        return Ok(None);
    }
    let listed = git_output(
        process_env,
        workspace_path,
        &[
            "rev-list",
            "--reverse",
            "--end-of-options",
            &format!("{lease}..{local_sha}"),
        ],
    )?;
    let repairs: Vec<String> = listed
        .split_whitespace()
        .filter(|sha| !sha.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    Ok((!repairs.is_empty()).then_some(repairs))
}

/// The merge commit when pull request `pr_number` is merged at `lease`.
/// `Ok(None)` is any other state, including a status the forge could not
/// confirm. A timeout is the caller's to surface.
fn merged_at_lease<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace_path: &Path,
    pr_number: &str,
    lease: &str,
) -> Result<Option<String>, OrbitError> {
    let pull_request = read_pr_status(host, workspace_path, pr_number)?;
    if !matches!(classify_pr_state(&pull_request), PrMergeState::Merged) {
        return Ok(None);
    }
    if pull_request.exact_head_sha.as_deref().unwrap_or_default() != lease {
        return Ok(None);
    }
    Ok(pull_request
        .exact_merge_commit
        .filter(|oid| !oid.is_empty()))
}

/// Whether `merge_commit` is on `origin/<base>` after a fresh fetch.
/// A timeout propagates. Any other fetch or ancestry failure means the merge
/// is not confirmed, so the caller keeps `push_lease_lost`.
fn merge_commit_on_base(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    base: &str,
    merge_commit: &str,
) -> Result<bool, OrbitError> {
    if let Err(error) = fetch_remote_base(process_env, workspace_path, base) {
        if error.is_timeout() {
            return Err(error);
        }
        tracing::warn!(
            base,
            error = %error,
            "review repair after merge skipped: origin base could not be fetched"
        );
        return Ok(false);
    }
    let remote_base = format!("refs/remotes/origin/{base}");
    git::is_ancestor(process_env, workspace_path, merge_commit, &remote_base)
}

/// Push `local_sha` to the evidence-hold ref, then to the durable candidate
/// ref. A refused evidence ref does not hide the repair: the fallback is
/// tried, and a double refusal is named rather than dropped.
fn preserve_review_repair<H: HostEnvironment + ?Sized>(
    host: &H,
    input: &Value,
    workspace_path: &Path,
    branch: &str,
    local_sha: &str,
) -> PreservedRepair {
    let mut evidence_failure = None;
    if let Some(target) = evidence_ref(branch) {
        match git_success(
            &host.run_settings().execution.delivery,
            workspace_path,
            &[
                "push",
                "--quiet",
                "origin",
                &format!("+{local_sha}:{target}"),
            ],
        ) {
            Ok(()) => return PreservedRepair::Ref(target),
            Err(error) => {
                tracing::warn!(
                    target = %target,
                    error = %error,
                    "review repair could not be pushed to the evidence ref"
                );
                evidence_failure = Some(error.to_string());
            }
        }
    }
    let Some(task_id) = completed_task_ids_from_input(input).and_then(|ids| ids.into_iter().next())
    else {
        return PreservedRepair::Unpushed(evidence_failure.unwrap_or_else(|| {
            "the run names no task, so the durable candidate ref was not tried".to_string()
        }));
    };
    let run_id = match required_job_run_id(input, "git_push") {
        Ok(run_id) => run_id.to_string(),
        Err(error) => {
            return PreservedRepair::Unpushed(format!(
                "{}; {error}",
                evidence_failure.unwrap_or_else(|| "evidence ref was not pushed".to_string())
            ));
        }
    };
    match carry_to_durable_ref(host, workspace_path, branch, local_sha, &task_id, &run_id) {
        Ok(reference) => PreservedRepair::Ref(reference),
        Err(reason) => {
            let prior =
                evidence_failure.unwrap_or_else(|| "evidence ref was not pushed".to_string());
            PreservedRepair::Unpushed(format!("{prior}; durable candidate ref: {reason}"))
        }
    }
}

/// `refs/heads/orbit-evidence/<branch>` when `branch` is safe to interpolate
/// into a refspec. Anything else skips the evidence ref and uses the fallback.
fn evidence_ref(branch: &str) -> Option<String> {
    if branch.is_empty()
        || branch.starts_with('-')
        || branch.contains("..")
        || branch.contains('@')
        || branch.contains(':')
        || branch.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    Some(format!("refs/heads/orbit-evidence/{branch}"))
}

fn review_repair_message(
    pr_number: &str,
    lease: &str,
    repairs: &[String],
    local_sha: &str,
    base: &str,
    preserved: &PreservedRepair,
) -> String {
    let shas = repairs.join(" ");
    let (where_kept, recipe) = match preserved {
        PreservedRepair::Ref(reference) => (
            format!("are preserved at {reference}"),
            format!(
                "  git fetch origin {reference}\n  git checkout -B review-repair origin/{base}\n  \
                 git cherry-pick {lease}..FETCH_HEAD"
            ),
        ),
        PreservedRepair::Unpushed(diagnostic) => (
            format!("stay in this worktree at {local_sha}; {diagnostic}"),
            format!(
                "  git checkout -B review-repair origin/{base}\n  git cherry-pick {lease}..{local_sha}"
            ),
        ),
    };
    format!(
        "{REVIEW_REPAIR_AFTER_MERGE} pull request #{pr_number} merged at {lease} while the \
         before-landing review's repair was still unpublished. Repair commits {shas} {where_kept}.\n\
         \nThe merged pull request does not contain this repair. Land it as a follow-up pull \
         request:\n{recipe}\nThen open a pull request from review-repair into {base}."
    )
}

fn push_output(
    decision: &str,
    branch: &str,
    local_sha: &str,
    remote_sha: Option<&str>,
    force_with_lease: bool,
    probe: &RemoteBranchProbe,
) -> Value {
    json!({
        "phase": "push",
        "decision": decision,
        "branch": branch,
        "local_sha": local_sha,
        "remote_sha_before": remote_sha,
        "force_with_lease": force_with_lease,
        "remote_probe_attempts": probe.attempts,
        "remote_probe_elapsed_ms": probe.elapsed_ms,
        "remote_probe_waited_ms": probe.waited_ms,
    })
}
