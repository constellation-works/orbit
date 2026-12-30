//! A terminal hook publishes preserved work without certifying that candidate.

use orbit_types::workflow::{FailureActivityCheckpoint, FailureHandoffDecision};

use super::identity::PublicationIdentity;
use super::observation::authenticated_checkpoint;
use super::resumed_recovery::authenticated_repair_parent;
use super::*;
use crate::app::run::host_validation_gates;
use crate::app::run::observe_run_delivery_for_task;
use crate::app::run::observe_task_delivery;
use crate::app::task::given_or_read_history;
use crate::runtime::Host;
use crate::runtime::Run;

/// Read context for [`observe_handoff_publication_with`].
#[derive(Clone, Copy)]
pub(super) struct HandoffReads<'a> {
    pub(super) history: Option<&'a [TaskHistoryEntry]>,
    pub(super) observational: bool,
    pub(super) allow_adoption_conflict: bool,
}

/// Whether `job`'s failure activity routes to the deterministic
/// `pr_failure_handoff` action and `receipt` names that same activity.
pub(super) fn routes_failure_handoff(job: &JobV2, receipt: &FailureActivityCheckpoint) -> bool {
    job.failure_activity.as_deref() == Some("pr_failure_handoff")
        && job
            .resolved_failure_activity
            .as_ref()
            .is_some_and(|activity| {
                activity.spec.deterministic_action() == Some("pr_failure_handoff")
            })
        && receipt.activity_name == "pr_failure_handoff"
}

pub(super) fn observe_handoff_publication(
    rt: &Run,
    source: JobRun,
    task: Task,
    state: PipelineState,
    definition: JobV2,
) -> Result<(JobRun, Task, SourceRepairBinding), OrbitError> {
    observe_handoff_publication_with(
        rt,
        source,
        task,
        state,
        definition,
        HandoffReads {
            history: None,
            observational: false,
            allow_adoption_conflict: false,
        },
    )
}

pub(super) fn observe_handoff_publication_with(
    rt: &Run,
    source: JobRun,
    task: Task,
    state: PipelineState,
    definition: JobV2,
    reads: HandoffReads<'_>,
) -> Result<(JobRun, Task, SourceRepairBinding), OrbitError> {
    let HandoffReads {
        history,
        observational,
        allow_adoption_conflict,
    } = reads;
    let checkpoint = state
        .failure_activity_checkpoint
        .as_ref()
        .ok_or_else(|| refuse("failure-handoff checkpoint missing"))?;
    let output = &checkpoint.output;
    // A completion failure kept the PR the run published through its own
    // pipeline steps; no `[BLOCKED]` PR exists to repair through this
    // provenance path. Explicit repair authenticates the inline chain.
    if FailureHandoffDecision::from_output(output)
        .is_some_and(FailureHandoffDecision::keeps_pipeline_publication)
    {
        return Err(refuse(
            "the run published its pull request through its own pipeline steps and its \
                 failure handoff kept that pull request, so there is no failure-handoff \
                 publication to repair. Inspect the original publishing run with \
                 orbit.run action resume with source_repair for explicitly authorized source work, \
                 or requeue the blocked task (`orbit task requeue`, MCP `orbit.task.recover` action `requeue`) \
                 once every required check has passed on its recorded head",
        ));
    }
    if allow_adoption_conflict
        && super::adoption_conflict::is_blocked_adoption_conflict_handoff(&state)
    {
        let prior = authenticate_adoption_conflict_prior(
            rt.host(),
            &source,
            &task,
            &state,
            &definition,
            reads,
        )?;
        let mut result = bind_source_publication_with(
            rt,
            source,
            task,
            state,
            definition,
            PublicationIdentity {
                branch: &prior.branch,
                head: &prior.head_sha,
                base_sha: &prior.base_sha,
                base_branch: &prior.base_branch,
                number: &prior.pull_request,
                allow_missing_branch: true,
                allow_base_only_merge: false,
                certified_tip: None,
                completion_repair_tip: None,
                preserved_review_tip: None,
            },
            observational,
        )?;
        if prior.pull_request_url != result.2.pull_request_url
            || prior.remote_url != result.2.remote_url
            || prior.repository != result.2.repository
        {
            return Err(refuse("failure-handoff PR repository identity disagrees"));
        }
        if let Some(candidate_head) = prior.candidate_head_sha.as_deref()
            && result.2.candidate_head_sha.is_none()
        {
            if !observation::is_exact_sha(candidate_head)
                || !observation::resolves_to_commit(&rt.base().paths().repo_root, candidate_head)?
            {
                return Err(refuse("adopted candidate object unavailable or inexact"));
            }
            result.2.candidate_head_sha = Some(candidate_head.to_string());
            result.2.candidate_ref = prior.candidate_ref;
        }
        return Ok(result);
    }
    let worktree = authenticated_checkpoint(&definition, &state, "worktree", "worktree_setup")?;
    // A generic resume's hook names the run whose worktree it reused; the
    // owner's immutable checkpoints then stand in for the preceding host
    // chain, and the resumed run contributes only its exact repair.
    let resumed = resumed_recovery(rt.host(), &source, &task.id)?;
    let (owner, owner_state, owner_definition) = match &resumed {
        Some(resumed) => (
            &resumed.owner,
            &resumed.owner_state,
            &resumed.owner_definition,
        ),
        None => (&source, &state, &definition),
    };
    let failed_index = definition
        .steps
        .iter()
        .position(|s| s.id == checkpoint.failed_step_id)
        .ok_or_else(|| refuse("failure-handoff failed step is absent from source definition"))?;
    if !routes_failure_handoff(&definition, checkpoint) {
        return Err(refuse(
            "failure-handoff activity disagrees: the source definition and checkpoint do not \
                 both name the pr_failure_handoff action; retain the original host receipt",
        ));
    }
    // The executor checkpoints only steps that completed, so the step that
    // failed has no recorded state; a recorded `failed` is equally valid. A
    // step recorded as anything else completed and cannot be the failed one.
    let failed_state = state.step_states.get(&(failed_index as u32));
    if !matches!(failed_state, None | Some(JobRunState::Failed))
        || field(output, "failed_step_id")? != checkpoint.failed_step_id
    {
        return Err(refuse(format!(
            "failure-handoff failed step disagrees: step `{}` is recorded as {} and the \
                 receipt names `{}`; retain the original host receipt",
            checkpoint.failed_step_id,
            failed_state.map_or_else(|| "not completed".to_string(), |s| format!("{s:?}")),
            field(output, "failed_step_id")?,
        )));
    }
    if field(output, "phase")? != "failure_handoff"
        || !FailureHandoffDecision::from_output(output)
            .is_some_and(FailureHandoffDecision::is_blocked_pull_request)
    {
        return Err(refuse(
            "failure-handoff receipt disagrees: it is not a published blocked-pull-request \
                 handoff; retain the original host receipt",
        ));
    }
    if field(output, "task_id")? != task.id
        || field(output, "handoff_run_id")? != source.run_id
        || field(output, "checkpoint_owner")? != owner.run_id
        || field(worktree, "job_run_id")? != owner.run_id
    {
        return Err(refuse(
            "failure-handoff ownership disagrees: the receipt's task, handoff run or \
                 checkpoint owner is not this task's run; retain the original host receipt",
        ));
    }
    if field(output, "original_base_sha")? != field(worktree, "base_sha")? {
        return Err(refuse(
            "failure-handoff base disagrees: the receipt's original base is not the run's \
                 worktree base; retain the original host receipt",
        ));
    }
    if !task.spec_digest_matches(field(output, "task_spec_digest")?) {
        return Err(refuse(
            "failure-handoff task specification digest disagrees: the task's description or \
                 acceptance criteria changed after the handoff; retain the original host receipt",
        ));
    }
    let branch = field(output, "branch")?;
    let head = field(output, "head_sha")?;
    let retained_base_sha = field(output, "target_base_sha")?;
    let mut base_sha = retained_base_sha;
    let number = field(output, "pr_number")?;
    let base_branch = source
        .input
        .as_ref()
        .and_then(|i| i.get("base_branch"))
        .and_then(Value::as_str)
        .unwrap_or("main");
    let prior = if owner
        .input
        .as_ref()
        .is_some_and(|i| i.get(SOURCE_REPAIR_KEY).is_some())
    {
        Some(source_repair_adopted_binding_with(
            rt.host(),
            owner,
            &task,
            worktree,
            authenticated_checkpoint(
                owner_definition,
                owner_state,
                "resume_candidate",
                "candidate_resume",
            )?,
            history,
        )?)
    } else {
        read_owner_publication_binding_with(
            rt.host(),
            &owner.run_id,
            false,
            observational,
            history,
        )?
    };
    if branch
        != prior
            .as_ref()
            .map_or(field(worktree, "head_ref")?, |b| b.branch.as_str())
        || prior
            .as_ref()
            .is_some_and(|b| b.pull_request != number || b.base_branch != base_branch)
        || output["push"]["phase"] != "push"
        || output["push"]["branch"] != branch
        || output["push"]["local_sha"] != head
        || !matches!(
            output["push"]["decision"].as_str(),
            Some(
                "performed_create"
                    | "performed_fast_forward"
                    | "performed_force_with_lease"
                    | "reused_current"
            )
        )
    {
        return Err(refuse(
            "failure-handoff publication branch, head, PR or push proof disagrees",
        ));
    }
    // A hook may commit dirty repairs after validation failed. Its immediate
    // parent must be the immutable setup base or a successful host candidate;
    // an arbitrary descendant supplied as a receipt is insufficient.
    let repo = &rt.base().paths().repo_root;
    let preservation = output
        .get("preservation_commit_created")
        .and_then(Value::as_bool)
        .ok_or_else(|| refuse("failure-handoff preservation decision missing"))?;
    for sha in [head, base_sha, field(worktree, "base_sha")?] {
        if !observation::is_exact_sha(sha) {
            return Err(refuse(
                "failure-handoff candidate/base identity is not exact",
            ));
        }
    }
    let parent = if preservation {
        if output
            .get("committed_files")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty)
        {
            return Err(refuse(
                "failure-handoff preservation commit lacks changed paths",
            ));
        }
        let commit = git2::Repository::open(repo)
            .and_then(|r| {
                r.find_commit(git2::Oid::from_str(head)?)
                    .map(|c| (c.parent_count(), c.parent_id(0)))
            })
            .map_err(|e| refuse(format!("failure-handoff commit unavailable: {e}")))?;
        if commit.0 != 1 {
            return Err(refuse(
                "failure-handoff preservation must be an exact single-parent commit",
            ));
        }
        commit.1.map_err(|e| refuse(e.to_string()))?.to_string()
    } else {
        head.to_string()
    };
    let parent = match &resumed {
        Some(resumed) => {
            authenticated_repair_parent(resumed, &definition, &state, worktree, &parent, repo)?
        }
        None => parent,
    };
    let (source_state, source_definition) = (&state, &definition);
    let (state, definition) = (owner_state, owner_definition);
    if state.pipeline.get("commit").is_some_and(|v| !v.is_null()) {
        authenticated_checkpoint(definition, state, "commit", "git_commit")?;
    }
    let commit = if observational {
        observe_run_delivery_for_task(rt, &owner.run_id, &task)?
    } else {
        observe_task_delivery(rt, &task.id, Some(&owner.run_id))?
    }
    .commit;
    let mut allowed = vec![field(worktree, "base_sha")?.to_string()];
    if matches!(
        commit.status,
        CommitObservationStatus::Committed | CommitObservationStatus::AlreadyCommitted
    ) && commit.base_sha.as_deref() == Some(field(worktree, "base_sha")?)
        && let Some(committed) = &commit.head_sha
    {
        allowed.push(committed.clone());
        // A handoff at the owner's failed sync can preserve the exact
        // host commit (or one preservation commit on it). In that case
        // the failed step contributes no head evidence.
        let preserved_before_sync =
            resumed.is_none() && checkpoint.failed_step_id == "sync_base" && parent == *committed;
        if !preserved_before_sync
            && state
                .pipeline
                .get("sync_base")
                .is_some_and(|v| !v.is_null())
        {
            let prepared =
                authenticated_checkpoint(definition, state, "prepare_branch", "pr_prepare")?;
            let sync = authenticated_checkpoint(definition, state, "sync_base", "git_rebase")?;
            let prepared_base = field(prepared, "base_sha")?;
            let synchronized_base = field(sync, "base_sha")?;
            let prepared_index = definition
                .steps
                .iter()
                .position(|step| step.id == "prepare_branch");
            let sync_index = definition
                .steps
                .iter()
                .position(|step| step.id == "sync_base");
            // Old receipts retained the prepared base; successful ordered host
            // checkpoints independently identify the synchronized base.
            if prepared_index >= sync_index
                || !observation::is_exact_sha(prepared_base)
                || !observation::is_exact_sha(synchronized_base)
                || !observation::is_git_ancestor(repo, prepared_base, synchronized_base)?
                || if output.get("synchronized_base_sha").is_some() {
                    retained_base_sha != synchronized_base
                        || output.get("synchronized_base_sha").and_then(Value::as_str)
                            != Some(synchronized_base)
                        || output.get("prepared_base_sha").and_then(Value::as_str)
                            != Some(prepared_base)
                } else {
                    retained_base_sha != prepared_base
                }
                || field(prepared, "phase")? != "prepare"
                || field(sync, "phase")? != "rebase"
                || field(prepared, "base_ref")? != field(sync, "base_ref")?
                || prepared.get("remote_sha").is_none()
                || prepared.get("remote_sha") != sync.get("remote_sha_before")
                || field(prepared, "head")? != branch
                || field(sync, "head")? != branch
                || field(prepared, "base")? != base_branch
                || field(sync, "base")? != base_branch
                || field(prepared, "head_sha")? != field(sync, "head_sha_before")?
                || !observation::is_git_ancestor(repo, committed, field(prepared, "head_sha")?)?
                || !observation::is_git_ancestor(repo, synchronized_base, field(sync, "head_sha")?)?
                || sync.get("rewritten").and_then(Value::as_bool)
                    != Some(field(sync, "head_sha_before")? != field(sync, "head_sha")?)
            {
                return Err(refuse(
                    "failure-handoff preceding host commit/synchronization disagrees",
                ));
            }
            base_sha = synchronized_base;
            let synchronized = field(sync, "head_sha")?;
            allowed.push(synchronized.into());
            // A host validation retry or before-PR reviewer may advance the
            // synchronized candidate. Reuse normal publication's
            // validation-repair, settlement and exact-head host validation
            // contract; the hook's push alone certifies no work.
            let checkpoint =
                |id: &str, action: &str| authenticated_checkpoint(definition, state, id, action);
            let implementation = if state.pipeline.get("validate").is_some_and(|v| !v.is_null()) {
                let tested = field(checkpoint("validate", "candidate_validate")?, "tested_head")?;
                super::publication::ValidationEvidence {
                    runtime: rt.stored(),
                    run_id: &owner.run_id,
                    task_id: &task.id,
                    base: base_sha,
                    branch,
                }
                .implementation_head(
                    definition,
                    state,
                    &checkpoint,
                    (synchronized, tested),
                )?
            } else {
                synchronized
            };
            if implementation != synchronized {
                allowed.push(implementation.into());
            }
            let reviewed = super::publication::reviewed_head(
                definition,
                state,
                &checkpoint,
                false,
                implementation,
                super::publication::ReviewBinding::new(
                    branch,
                    base_sha,
                    &host_validation_gates(rt).gates.required_validation_commands,
                    &given_or_read_history(rt.stored(), &task.id, history)?,
                ),
                repo,
            )?;
            allowed.push(reviewed.into());
        }
    }
    // A resumed repair starts from the owner's latest host candidate; an
    // earlier ancestor would attribute host-certified history to it.
    let contiguous = match &resumed {
        Some(_) => allowed.last() == Some(&parent),
        None => allowed.contains(&parent),
    };
    if !contiguous || !observation::is_git_ancestor(repo, field(worktree, "base_sha")?, head)? {
        return Err(refuse(
            "failure-handoff candidate lacks an authenticated preservation parent",
        ));
    }
    for id in ["push", "landing_push"] {
        if state.pipeline.get(id).is_some_and(|v| !v.is_null()) {
            let published = authenticated_checkpoint(definition, state, id, "git_push")?;
            if field(published, "phase")? != "push"
                || field(published, "branch")? != branch
                || !observation::is_git_ancestor(repo, field(published, "local_sha")?, head)?
            {
                return Err(refuse(
                    "failure-handoff contradicts preceding host publication",
                ));
            }
        }
    }
    if let Some(pr) = state.pipeline.get("pr_open").filter(|v| !v.is_null()) {
        let authenticated = authenticated_checkpoint(definition, state, "pr_open", "pr_open")?;
        if pr != authenticated
            || pr["pr_number"] != number
            || pr["head"] != branch
            || pr["base"] != base_branch
        {
            return Err(refuse(
                "failure-handoff contradicts preceding PR publication",
            ));
        }
    }
    let checkpoint_owner = resumed
        .as_ref()
        .map(|resumed| resumed.binding())
        .transpose()?;
    let mut result = bind_source_publication_with(
        rt,
        source.clone(),
        task.clone(),
        source_state.clone(),
        source_definition.clone(),
        PublicationIdentity {
            branch,
            head,
            base_sha,
            base_branch,
            number,
            allow_missing_branch: true,
            allow_base_only_merge: false,
            certified_tip: None,
            completion_repair_tip: None,
            preserved_review_tip: None,
        },
        observational,
    )?;
    if field(output, "pr_url")? != result.2.pull_request_url
        || prior.as_ref().is_some_and(|b| {
            b.remote_url != result.2.remote_url || b.repository != result.2.repository
        })
    {
        return Err(refuse("failure-handoff PR repository identity disagrees"));
    }
    result.2.checkpoint_owner = checkpoint_owner;
    Ok(result)
}

fn authenticate_adoption_conflict_prior(
    rt: &Host,
    source: &JobRun,
    task: &Task,
    state: &PipelineState,
    definition: &JobV2,
    reads: HandoffReads<'_>,
) -> Result<SourceRepairBinding, OrbitError> {
    if resumed_recovery(rt, source, &task.id)?.is_some() {
        return Err(refuse(
            "blocked_adoption_conflict handoff cannot reuse another run's worktree",
        ));
    }
    let verified = super::adoption_conflict::authenticate_blocked_adoption_conflict(
        rt.stored(),
        source,
        task,
        state,
        definition,
        true,
    )?;
    let worktree = authenticated_checkpoint(definition, state, "worktree", "worktree_setup")?;
    let prior = if source
        .input
        .as_ref()
        .is_some_and(|i| i.get(SOURCE_REPAIR_KEY).is_some())
    {
        source_repair_adopted_binding_with(
            rt,
            source,
            task,
            worktree,
            authenticated_checkpoint(definition, state, "resume_candidate", "candidate_resume")?,
            reads.history,
        )?
    } else {
        read_owner_publication_binding_with(
            rt,
            &source.run_id,
            false,
            reads.observational,
            reads.history,
        )?
        .ok_or_else(|| {
            refuse(
                "blocked_adoption_conflict handoff lacks an authenticated prior publication binding",
            )
        })?
    };
    let base_branch = source
        .input
        .as_ref()
        .and_then(|i| i.get("base_branch"))
        .and_then(Value::as_str)
        .unwrap_or("main");
    if verified.branch != prior.branch
        || verified.pull_request != prior.pull_request
        || verified.reused_head_sha != prior.head_sha
        || prior.base_branch != base_branch
    {
        return Err(refuse(
            "blocked_adoption_conflict handoff disagrees with the adopted publication identity",
        ));
    }
    Ok(prior)
}
