//! Authenticate the host commit, review, synchronization and publication chain.

use orbit_types::plugin::is_sha1_commit_id;
use orbit_types::workflow::{SuccessfulCheckpoint, pr_auto_fix_pushes};

use super::proof::PublicationReads;
use super::*;
use crate::app::task;
use crate::runtime::Run;
use crate::runtime::Stored;

const MAX_HELD_RETRY_HOPS: usize = 64;

/// `git ls-remote --exit-code` exits 2 when the remote has no matching ref.
const LS_REMOTE_NO_MATCH: i32 = 2;

#[derive(Clone, Copy)]
pub(super) enum PublicationMode {
    Automatic,
    Explicit { allow_base_only_merge: bool },
}

/// How a nonzero exit status from a remote-branch read is classified.
/// Process-launch and deadline errors occur before Git returns an exit status,
/// so they propagate from the runner in either mode.
#[derive(Clone, Copy)]
pub(super) enum RemoteReadFailure {
    /// Any nonzero exit status refuses the source repair, including the
    /// absent-branch status.
    Refusal,
    /// A verdict-bound read: a nonzero exit other than the absent-branch
    /// status is an operational error because it is not an answer about the
    /// candidate. The absent-branch status still refuses.
    Operational,
}

impl crate::app::run::TaskPort<'_> {
    /// The task's newest `task_pr_pipeline` run when it is `Held`.
    pub(in crate::app::run::resume::source_repair) fn newest_held_delivery_run(
        &self,
        task: &Task,
    ) -> Result<Option<JobRun>, OrbitError> {
        let rt = self.0;
        let newest = rt
            .stored()
            .stores()
            .jobs()
            .list_job_runs_filtered(&JobRunQuery {
                job_id: Some(orbit_types::workflow::TASK_PR_PIPELINE_JOB.into()),
                task_id: Some(task.id.clone()),
                limit: Some(1),
                include_steps: false,
                ..Default::default()
            })?;
        match newest.first().filter(|run| run.state == JobRunState::Held) {
            Some(listed) => crate::app::run::get_job_run_backend(rt.stored(), &listed.run_id),
            None => Ok(None),
        }
    }

    /// The task's newest delivery run with its lineage `[bound_id, ..., run]`
    /// when it is a held completion retry of `bound_id`
    /// ([`held_completion_retry_lineage`]). A retry the lineage refuses is
    /// `None`: the bound run's own publication is then the one judged.
    pub(in crate::app::run::resume::source_repair) fn newest_held_completion_retry(
        &self,
        task: &Task,
        bound_id: &str,
    ) -> Result<Option<(JobRun, Vec<String>)>, OrbitError> {
        let Some(held) = self
            .newest_held_delivery_run(task)?
            .filter(|run| run.run_id != bound_id)
        else {
            return Ok(None);
        };
        Ok(
            held_completion_retry_lineage(self.0.stored(), &held, task, Some(bound_id))
                .ok()
                .flatten()
                .map(|lineage| (held, lineage)),
        )
    }
}

pub(super) fn observe_published_source(
    rt: &Run,
    source: JobRun,
    task: Task,
    mode: PublicationMode,
    held_retry_lineage: Option<&[String]>,
) -> Result<(JobRun, Task, SourceRepairBinding), OrbitError> {
    let (explicit, allow_base_only_merge) = match mode {
        PublicationMode::Automatic => (false, false),
        PublicationMode::Explicit {
            allow_base_only_merge,
        } => (true, allow_base_only_merge),
    };
    observe_publication_checkpoints(
        rt,
        source,
        task,
        explicit,
        false,
        held_retry_lineage,
        allow_base_only_merge,
    )
}

pub(super) fn observe_held_retry_source(
    rt: &Run,
    source: JobRun,
    task: Task,
    lineage: &[String],
    allow_base_only_merge: bool,
) -> Result<(JobRun, Task, SourceRepairBinding), OrbitError> {
    observe_publication_checkpoints(
        rt,
        source,
        task,
        true,
        false,
        Some(lineage),
        allow_base_only_merge,
    )
}

/// [`observe_published_source`] for an operator requeue of the
/// escalation `source`'s final recovery recorded. The requeue
/// authenticates the run's completion-failure receipt first and records
/// the `requeued` decision that supersedes the escalation, so the next
/// run's adoption passes the guard this skips.
pub(super) fn observe_escalated_publication_with(
    rt: &Run,
    source: JobRun,
    task: Task,
    held_retry_lineage: Option<&[String]>,
    history: Option<&[TaskHistoryEntry]>,
    observational: bool,
) -> Result<(JobRun, Task, SourceRepairBinding), OrbitError> {
    observe_publication_checkpoints_with(
        rt,
        source,
        task,
        true,
        false,
        PublicationReads {
            explicit: false,
            held_retry_lineage,
            history,
            observational,
        },
    )
}

/// Whether `state`'s `failure_activity_checkpoint`, if present, is a
/// `pr_failure_handoff` receipt that kept the run's pipeline publication for
/// `task_id` (as opposed to opening a separate `[BLOCKED]` PR or holding a
/// pre-PR candidate). When `allowed_runs` is `Some`, `handoff_run_id` must
/// belong to that lineage.
fn failure_handoff_keeps_pipeline_publication(
    state: &PipelineState,
    task_id: &str,
    allowed_runs: Option<&[String]>,
) -> bool {
    let Some(receipt) = state.failure_activity_checkpoint.as_ref() else {
        return true;
    };
    let output = &receipt.output;
    let run_ok = match allowed_runs {
        Some(runs) => output
            .get("handoff_run_id")
            .and_then(Value::as_str)
            .is_some_and(|id| runs.iter().any(|candidate| candidate == id)),
        None => output
            .get("handoff_run_id")
            .and_then(Value::as_str)
            .is_some_and(|id| !id.is_empty()),
    };
    run_ok
        && receipt.activity_name == "pr_failure_handoff"
        && orbit_types::workflow::FailureHandoffDecision::from_output(output)
            .is_some_and(orbit_types::workflow::FailureHandoffDecision::keeps_pipeline_publication)
        && output.get("candidate_preserved").and_then(Value::as_bool) == Some(true)
        && output.get("task_id").and_then(Value::as_str) == Some(task_id)
        && output.get("failed_step_id").and_then(Value::as_str)
            == Some(receipt.failed_step_id.as_str())
}

/// The stopped owner-local completion-retry chain `[owner, ..., source]`
/// when `source` is a conclusively stopped `Held` run that reused
/// `owner_id` (defaulting to `task.job_run_id`)'s published checkpoints
/// without replacing that publication (no `failure_activity_checkpoint`,
/// or only one keeping the pipeline publication), or that republished the
/// owner's pull request from the owner's worktree through its own
/// final-recovery resume.
pub(super) fn held_completion_retry_lineage(
    rt: &Stored,
    source: &JobRun,
    task: &Task,
    owner_id: Option<&str>,
) -> Result<Option<Vec<String>>, OrbitError> {
    let Some(owner_id) = owner_id.or(task.job_run_id.as_deref()) else {
        return Ok(None);
    };
    if source.state != JobRunState::Held
        || owner_id == source.run_id
        || source.retry_source_run_id.is_none()
    {
        return Ok(None);
    }
    let Some(source_state) = crate::app::run::read_run_state(rt, &source.run_id)? else {
        return Ok(None);
    };
    if source_state.run_id != source.run_id
        || source_state.job_id != source.job_id
        || !failure_handoff_keeps_pipeline_publication(&source_state, &task.id, None)
        || source_state
            .pipeline
            .get("worktree")
            .and_then(|v| v.get("job_run_id"))
            .and_then(Value::as_str)
            != Some(owner_id)
        || source_state.pipeline.get("push").is_none_or(Value::is_null)
        || source_state
            .pipeline
            .get("pr_open")
            .is_none_or(Value::is_null)
    {
        return Ok(None);
    }
    let Some(local) = rt.automation_machine_identity() else {
        return Ok(None);
    };
    let mut chain = vec![source.run_id.clone()];
    let mut seen = BTreeSet::from([source.run_id.clone()]);
    let mut child = source.clone();
    let owner = loop {
        if chain.len() > MAX_HELD_RETRY_HOPS {
            return Err(refuse("held completion retry lineage is unbounded"));
        }
        if child
            .input
            .as_ref()
            .is_some_and(|i| i.get(SOURCE_REPAIR_KEY).is_some())
        {
            return Ok(None);
        }
        let Some(parent_id) = child.retry_source_run_id.as_deref() else {
            return Ok(None);
        };
        if !seen.insert(parent_id.to_string()) {
            return Err(refuse("held completion retry lineage repeats a run"));
        }
        let parent = crate::app::run::get_job_run_backend(rt, parent_id)?
            .ok_or_else(|| refuse("held completion retry ancestor is missing"))?;
        if parent.job_id != orbit_types::workflow::TASK_PR_PIPELINE_JOB
            || parent.created_at >= child.created_at
            || !parent.state.is_terminal()
            || parent.finished_at.is_none()
            || run_owner_liveness(&parent) != RunOwnerLiveness::Stopped
            || parent
                .executed_on
                .as_ref()
                .is_none_or(|o| o.machine_id != local)
            || rt.stores().jobs().local_pull_for_run(parent_id)?.is_some()
            || parent.input.as_ref().is_none_or(|i| {
                i.get("claimed").and_then(Value::as_bool) == Some(true)
                    || carried_task_ids(i) != BTreeSet::from([task.id.clone()])
            })
        {
            return Err(refuse(
                "held completion retry lineage contains an active, foreign or non-matching run",
            ));
        }
        chain.push(parent.run_id.clone());
        if parent.run_id == owner_id {
            break parent;
        }
        let parent_state = crate::app::run::read_run_state(rt, parent_id)?
            .ok_or_else(|| refuse("held completion retry ancestor checkpoints missing"))?;
        if !failure_handoff_keeps_pipeline_publication(&parent_state, &task.id, None) {
            return Ok(None);
        }
        child = parent;
    };
    let owner_state = crate::app::run::read_run_state(rt, &owner.run_id)?
        .ok_or_else(|| refuse("checkpoint owner state is missing"))?;
    if owner_state.run_id != owner.run_id
        || owner_state.job_id != owner.job_id
        || !failure_handoff_keeps_pipeline_publication(
            &owner_state,
            &task.id,
            Some(std::slice::from_ref(&owner.run_id)),
        )
        || !failure_handoff_keeps_pipeline_publication(&source_state, &task.id, Some(&chain))
    {
        return Ok(None);
    }
    if source_state.pipeline.get("worktree") != owner_state.pipeline.get("worktree") {
        return Err(refuse(
            "held completion retry publication checkpoints disagree with owner",
        ));
    }
    // A retry whose own final recovery resumed before `commit` republished
    // the owner's pull request from the owner's worktree [ORB-34198]. Its
    // checkpoints then carry its own host chain, which the publication proof
    // authenticates from its state; the owner's no longer describe it.
    if republished_by_own_recovery(&source_state, &owner_state, &source.run_id, &task.id) {
        chain.reverse();
        return Ok(Some(chain));
    }
    for key in ["commit", "prepare_branch", "sync_base", "push", "pr_open"] {
        if source_state.pipeline.get(key) != owner_state.pipeline.get(key) {
            return Err(refuse(
                "held completion retry publication checkpoints disagree with owner",
            ));
        }
    }
    for key in [
        "resume_candidate",
        "review_gate_settle",
        "review_validate",
        "landing_review_gate_settle",
        "landing_review_validate",
        "landing_push",
    ] {
        if source_state.pipeline.get(key).is_some_and(|v| !v.is_null())
            && source_state.pipeline.get(key) != owner_state.pipeline.get(key)
        {
            return Err(refuse(
                "held completion retry review checkpoints disagree with owner",
            ));
        }
    }
    chain.reverse();
    Ok(Some(chain))
}

/// Whether the held retry `source_id` replaced the owner's publication
/// checkpoints only by republishing the same pull request: its own applied
/// final-recovery `resume` for `task_id` is recorded, and its `push` and
/// `pr_open` name the owner's branch, pull request and base. The caller has
/// already required the owner's worktree.
pub(super) fn republished_by_own_recovery(
    source_state: &PipelineState,
    owner_state: &PipelineState,
    source_id: &str,
    task_id: &str,
) -> bool {
    use orbit_types::workflow::{FinalRecoveryCheckpointOutcome, FinalRecoveryDecision};
    let own_resume = source_state.final_recovery.as_ref().is_some_and(|receipt| {
        receipt.key.run_id == source_id
            && receipt.task_id == task_id
            && matches!(receipt.decision, Some(FinalRecoveryDecision::Resume { .. }))
            && matches!(
                receipt.outcome,
                Some(FinalRecoveryCheckpointOutcome::Resume)
            )
    });
    let republished = ["commit", "prepare_branch", "sync_base", "push", "pr_open"]
        .iter()
        .any(|key| source_state.pipeline.get(*key) != owner_state.pipeline.get(*key));
    let same = |step: &str, keys: &[&str]| {
        keys.iter().all(|key| {
            let value = |state: &PipelineState| {
                state
                    .pipeline
                    .get(step)
                    .and_then(|output| output.get(*key))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            };
            value(source_state).is_some() && value(source_state) == value(owner_state)
        })
    };
    own_resume
        && republished
        && same("push", &["branch"])
        && same("pr_open", &["pr_number", "pr_url", "head", "base"])
}

fn observe_publication_checkpoints(
    rt: &Run,
    source: JobRun,
    task: Task,
    explicit: bool,
    escalation_requeue: bool,
    held_retry_lineage: Option<&[String]>,
    allow_base_only_merge: bool,
) -> Result<(JobRun, Task, SourceRepairBinding), OrbitError> {
    observe_publication_checkpoints_with(
        rt,
        source,
        task,
        escalation_requeue,
        allow_base_only_merge,
        PublicationReads {
            explicit,
            held_retry_lineage,
            history: None,
            observational: false,
        },
    )
}

fn observe_publication_checkpoints_with(
    rt: &Run,
    source: JobRun,
    task: Task,
    escalation_requeue: bool,
    allow_base_only_merge: bool,
    reads: PublicationReads<'_>,
) -> Result<(JobRun, Task, SourceRepairBinding), OrbitError> {
    let PublicationReads {
        explicit,
        history,
        observational,
        ..
    } = reads;
    let source_id = source.run_id.as_str();
    let task_id = task.id.as_str();
    let state = crate::app::run::read_run_state(rt.stored(), source_id)?
        .ok_or_else(|| refuse("source checkpoints missing"))?;
    if state.run_id != source_id || state.job_id != source.job_id {
        return Err(refuse("source checkpoint identity or claim mismatch"));
    }
    let definition = source_repair_definition(rt.host(), &source)?;
    let job = &definition;
    let inline = explicit
        && source.state == JobRunState::Failed
        && inline_publication::kept_inline_publication(&state);
    if explicit
        && state.failure_activity_checkpoint.is_some()
        && source.state == JobRunState::Failed
    {
        if inline {
            inline_publication::authenticate_kept_inline_receipt(&source, &task, &state, job)?;
        } else {
            return observe_handoff_publication_with(
                rt,
                source,
                task,
                state,
                definition,
                HandoffReads {
                    history,
                    observational,
                    allow_adoption_conflict: true,
                },
            );
        }
    }
    if !escalation_requeue
        && !inline
        && source.state == JobRunState::Failed
        && matches!(
            task::recorded_final_recovery_with(rt.stored(), task_id, source_id, history)?,
            Some(crate::app::task::FinalRecoveryOutcome::Escalated { .. })
        )
        && source
            .input
            .as_ref()
            .is_none_or(|i| i.get(SOURCE_REPAIR_KEY).is_none())
    {
        return Err(refuse(
            "stopped escalated publication requires original operator admission or authenticated failure-handoff evidence",
        ));
    }
    let proof = authenticate_publication_chain_with(rt, &source, &task, &state, job, reads)?;
    let binding = bind_source_publication_with(
        rt,
        source.clone(),
        task.clone(),
        state.clone(),
        definition.clone(),
        super::identity::PublicationIdentity {
            branch: &proof.branch,
            head: &proof.head,
            base_sha: &proof.base_sha,
            base_branch: &proof.base_branch,
            number: &proof.number,
            allow_missing_branch: false,
            allow_base_only_merge,
            certified_tip: proof.certified_tip.as_ref(),
            completion_repair_tip: proof.completion_repair_tip.as_ref(),
            preserved_review_tip: proof.preserved_review_tip.as_ref(),
        },
        observational,
    )?;
    if proof
        .url
        .as_deref()
        .is_some_and(|url| url != binding.2.pull_request_url)
        || proof.adopted.as_ref().is_some_and(|prior| {
            prior.repository != binding.2.repository || prior.remote_url != binding.2.remote_url
        })
    {
        return Err(refuse("checkpoint PR repository identity disagrees"));
    }
    if inline {
        let receipt = &state
            .failure_activity_checkpoint
            .as_ref()
            .ok_or_else(|| refuse("kept publication receipt missing"))?
            .output;
        if field(receipt, "pr_number")? != binding.2.pull_request
            || field(receipt, "pr_url")? != binding.2.pull_request_url
        {
            return Err(refuse(
                "kept publication receipt contradicts original PR proof",
            ));
        }
    }
    Ok(binding)
}

/// Whether a source-repair identity is a full SHA-1 object name.
pub(super) fn is_exact_sha(sha: &str) -> bool {
    is_sha1_commit_id(sha)
}

/// Read Git output with the deadline and refusal appropriate to the observation.
pub(super) fn read_git_observation(
    repo: &std::path::Path,
    args: &[&str],
    completion: bool,
) -> Result<String, OrbitError> {
    let output = run_git_observation(repo, args)?;
    if !output.success {
        return Err(if completion {
            refuse("completion Git observation failed")
        } else {
            refuse(format!("Git observation failed: {}", output.stderr))
        });
    }
    Ok(output.stdout.trim().to_string())
}

/// [`read_git_observation`] of the remote's `refs/heads/<branch>` through
/// `git ls-remote --exit-code`. Nonzero Git exit statuses are classified by
/// `failure`: exit 2, which means the branch is absent, refuses in either
/// mode; other nonzero statuses are operational errors in
/// [`RemoteReadFailure::Operational`] and refusals in
/// [`RemoteReadFailure::Refusal`]. Process-launch errors (reported as
/// `Execution`) and deadline errors (reported as `ProcessTimeout`) occur
/// before an exit status is available and propagate in either mode.
pub(super) fn read_remote_branch_head(
    repo: &std::path::Path,
    branch: &str,
    failure: RemoteReadFailure,
) -> Result<String, OrbitError> {
    let reference = format!("refs/heads/{branch}");
    let output = run_git_observation(repo, &["ls-remote", "--exit-code", "origin", &reference])?;
    if !output.success {
        return Err(
            if matches!(failure, RemoteReadFailure::Operational)
                && output.code != Some(LS_REMOTE_NO_MATCH)
            {
                OrbitError::Execution(format!(
                    "`git ls-remote origin {reference}` could not read the remote: {}",
                    output.stderr.trim()
                ))
            } else {
                refuse(format!("Git observation failed: {}", output.stderr))
            },
        );
    }
    Ok(output.stdout.trim().to_string())
}

/// Run `git` with the deadline its first argument calls for.
fn run_git_observation(
    repo: &std::path::Path,
    args: &[&str],
) -> Result<orbit_common::fs::git::GitCommandOutput, OrbitError> {
    use orbit_common::fs::git::{GIT_LOCAL_TIMEOUT, GIT_REMOTE_TIMEOUT, run_git_within};
    let timeout = if matches!(args.first(), Some(&"ls-remote" | &"fetch")) {
        GIT_REMOTE_TIMEOUT
    } else {
        GIT_LOCAL_TIMEOUT
    };
    run_git_within(&orbit_common::Env::capture(), repo, args, timeout)
}

/// Non-success Git exits, including errors, never establish ancestry.
pub(super) fn is_git_ancestor(
    repo: &std::path::Path,
    ancestor: &str,
    descendant: &str,
) -> Result<bool, OrbitError> {
    Ok(matches!(
        orbit_common::fs::git::git_ancestry(
            &orbit_common::Env::capture(),
            repo,
            ancestor,
            descendant
        )?,
        orbit_common::fs::git::GitAncestry::Ancestor
    ))
}

/// Verify that the supplied name resolves exactly to the same commit.
pub(super) fn resolves_to_commit(repo: &std::path::Path, sha: &str) -> Result<bool, OrbitError> {
    Ok(read_git_observation(
        repo,
        &["rev-parse", "--verify", &format!("{sha}^{{commit}}")],
        false,
    )? == sha)
}

/// The head `published` reaches through the repaired heads any run in `lineage`
/// recorded as `pr_auto_fix_pushed` on pull request `number`, each one taken
/// only from the head before it. A push another run or actor recorded, or one
/// that does not continue the chain, is not followed.
pub(super) fn auto_fix_advanced_head(
    history: &[TaskHistoryEntry],
    lineage: &[String],
    number: &str,
    published: &str,
) -> String {
    let recorded = history
        .iter()
        .filter(|entry| entry.by == "system")
        .cloned()
        .collect::<Vec<_>>();
    let mut head = published.to_string();
    for push in pr_auto_fix_pushes(&recorded, number) {
        if lineage.iter().any(|run_id| run_id == &push.run_id) && push.from_head_sha == head {
            head = push.to_head_sha;
        }
    }
    head
}

pub(super) fn authenticated_checkpoint<'a>(
    job: &JobV2,
    state: &'a PipelineState,
    id: &str,
    action: &str,
) -> Result<&'a Value, OrbitError> {
    let index = job
        .steps
        .iter()
        .position(|step| step.id == id)
        .ok_or_else(|| refuse(format!("source definition lacks {id}")))? as u32;
    if !matches!(&job.steps[index as usize].body, JobV2StepBody::Target(target)
        if target.activity_name.as_deref() == Some(action)
        && matches!(&target.spec, ActivityV2Spec::Deterministic(spec) if spec.action == action))
    {
        return Err(refuse(format!(
            "{id} is not the authenticated host {action} action"
        )));
    }
    let output = state
        .pipeline
        .get(id)
        .ok_or_else(|| refuse(format!("source lacks {id} evidence")))?;
    if !matches!(
        state.successful_checkpoint(index, id),
        SuccessfulCheckpoint::Recorded(_)
    ) {
        return Err(refuse(format!(
            "{id} checkpoint is not authenticated success"
        )));
    }
    Ok(output)
}
