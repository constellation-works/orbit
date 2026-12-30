//! Read-only publication proof for recovery, desktop review and settlement.

use orbit_types::workflow::{
    RunCompletion, is_claimed_run, pr_auto_fix_head_chain, run_completion,
};

use super::observation::{authenticated_checkpoint, republished_by_own_recovery};
use super::*;
use crate::app::run::TaskPort;
use crate::app::run::get_job_run_backend;
use crate::app::run::host_validation_gates;
use crate::app::run::observe_task_delivery;
use crate::app::run::read_run_state;
use crate::app::run::show_job_run_observed;
use crate::app::task;
use crate::app::task::NativePublicationIdentity;
use crate::runtime::Run;

/// The flags a publication-chain read takes: the explicit operator path, the
/// held retry lineage, preloaded history, and whether the read observes.
#[derive(Clone, Copy)]
pub(super) struct PublicationReads<'a> {
    pub(super) explicit: bool,
    pub(super) held_retry_lineage: Option<&'a [String]>,
    pub(super) history: Option<&'a [TaskHistoryEntry]>,
    pub(super) observational: bool,
}

/// Authenticated publication identity, independent of recovery admission.
pub(crate) struct NativePublicationProof {
    pub(crate) branch: String,
    pub(crate) head: String,
    /// The authenticated run that published this revision.
    pub(crate) publisher: String,
    /// Earlier publication replaced by a host-authenticated push, if any.
    pub(crate) replaced_head: Option<String>,
    pub(crate) base_sha: String,
    pub(crate) base_branch: String,
    pub(crate) number: String,
    pub(crate) url: Option<String>,
    pub(super) adopted: Option<SourceRepairBinding>,
    /// The unpublished tip the source's certified chases carried `head` to.
    pub(super) certified_tip: Option<super::certified_rebase::CertifiedRebaseTip>,
    /// The unpublished local completion-repair commit awaiting re-review.
    pub(super) completion_repair_tip: Option<super::publication::CompletionRepairTip>,
    /// The preserved landing-review fix commit carried to a durable ref.
    pub(super) preserved_review_tip: Option<super::publication::PreservedReviewTip>,
}

impl From<NativePublicationProof> for NativePublicationIdentity {
    fn from(proof: NativePublicationProof) -> Self {
        Self {
            branch: proof.branch,
            head: proof.head,
            publisher: proof.publisher,
            replaced_head: proof.replaced_head,
            base_sha: proof.base_sha,
            base_branch: proof.base_branch,
            number: proof.number,
            url: proof.url,
        }
    }
}

/// Prove what a stopped native run published before external settlement.
/// An absent inline PR checkpoint leaves other settlement routes in place.
/// Once a checkpoint claims a publication, failure to authenticate it
/// must not fall back to the author and branch-name heuristic.
pub(crate) fn stopped_native_settlement_proof(
    rt: &Run,
    task: &Task,
    check_hold: bool,
) -> Result<Option<NativePublicationProof>, OrbitError> {
    let Some(machine) = task.job_run_machine.as_ref().filter(|machine| {
        rt.stored().automation_machine_identity() == Some(machine.machine_id.as_str())
    }) else {
        return Ok(None);
    };
    let Some(run_id) = task.job_run_id.as_deref() else {
        return Ok(None);
    };
    let Some(source) = get_job_run_backend(rt.stored(), run_id)? else {
        return Ok(None);
    };
    let backlog = task.status == TaskStatus::Backlog;
    let owner_local_single_task =
        |run: &JobRun, check_completion: bool| -> Result<bool, OrbitError> {
            Ok(run.job_id == orbit_types::workflow::TASK_PR_PIPELINE_JOB
                && run
                    .executed_on
                    .as_ref()
                    .is_some_and(|origin| origin.machine_id == machine.machine_id)
                && run.input.as_ref().is_some_and(|input| {
                    (!check_completion || run_completion(input) == Some(RunCompletion::Done))
                        && !is_claimed_run(input)
                        && carried_task_ids(input) == BTreeSet::from([task.id.clone()])
                })
                && rt
                    .stored()
                    .stores()
                    .jobs()
                    .local_pull_for_run(&run.run_id)?
                    .is_none())
        };
    if !owner_local_single_task(&source, !backlog)? {
        return Ok(None);
    }
    // A backlog task whose resumed delivery stopped held on a busy deferred
    // footprint published nothing of its own; authenticate the preserved
    // owner publication it adopted [ORB-24993].
    let (run_id, source, adopted_through_footprint) = if backlog
        && let Some(adopted_id) = if check_hold {
            published_owner::footprint_held_adopted_source(rt.host(), &source)?
        } else {
            published_owner::footprint_held_settlement_source(rt.host(), &source)?
        } {
        let Some(adopted) = get_job_run_backend(rt.stored(), &adopted_id)? else {
            return Ok(None);
        };
        if !owner_local_single_task(&adopted, false)? {
            return Ok(None);
        }
        (adopted_id, adopted, true)
    } else {
        (run_id.to_string(), source, false)
    };
    let run_id = run_id.as_str();
    let Some(state) = read_run_state(rt.stored(), run_id)?.filter(|state| {
        state
            .pipeline
            .get("pr_open")
            .is_some_and(|pr| !pr.is_null())
    }) else {
        // A completion rebase or base refresh presupposes a publication.
        // Losing its checkpoint must not downgrade settlement to a branch-name match.
        if task::get_task_history(rt.stored(), &task.id)?
            .iter()
            .any(|entry| completion_mutation_requires_publication_checkpoint(entry, run_id))
        {
            return Err(refuse(
                "the completion mutation has no authenticated publication checkpoint. \
                 Verify the exact head and its required checks before retrying settlement",
            ));
        }
        return Ok(None);
    };
    // Claim liveness is checked by settlement before observing the
    // publication and again when writing. Past claims do not change who
    // published the current native candidate.
    if !source.state.is_terminal()
        || !run_finished_and_owner_stopped(&source)
        || state.run_id != run_id
        || state.job_id != source.job_id
    {
        return Err(refuse(
            "publication does not belong to a stopped native delivery",
        ));
    }
    // A held completion retry (an out-of-run auto-fix hand-back) leaves the
    // task bound to `run_id`, yet its auto-fix pushes and its own
    // final-recovery republication are Orbit's publication of this pull
    // request [ORB-34198]. Judge the newest one through its lineage.
    let (source, state, lineage) = if adopted_through_footprint {
        let lineage = if published_owner::held_for_review_decision(&source)
            && let Some(owner_id) = state
                .pipeline
                .get("worktree")
                .and_then(|worktree| worktree.get("job_run_id"))
                .and_then(Value::as_str)
                .filter(|owner| *owner != run_id)
        {
            held_completion_retry_lineage(rt.stored(), &source, task, Some(owner_id))?
        } else {
            None
        };
        (source, state, lineage)
    } else {
        match TaskPort(rt).newest_held_completion_retry(task, run_id)? {
            Some((retry, lineage))
                if retry.input.as_ref().is_some_and(|input| {
                    (backlog || run_completion(input) == Some(RunCompletion::Done))
                        && !is_claimed_run(input)
                }) && rt
                    .stored()
                    .stores()
                    .jobs()
                    .local_pull_for_run(&retry.run_id)?
                    .is_none() =>
            {
                let retry_state = read_run_state(rt.stored(), &retry.run_id)?
                    .ok_or_else(|| refuse("held completion retry checkpoints missing"))?;
                if retry_state.run_id != retry.run_id || retry_state.job_id != retry.job_id {
                    return Err(refuse(
                        "publication does not belong to a stopped native delivery",
                    ));
                }
                (retry, retry_state, Some(lineage))
            }
            _ => (source, state, None),
        }
    };
    let run_id = source.run_id.as_str();
    if let Some(digest) = state
        .failure_activity_checkpoint
        .as_ref()
        .and_then(|receipt| receipt.output["task_spec_digest"].as_str())
        && !task.spec_digest_matches(digest)
    {
        return Err(refuse("task specification changed after publication"));
    }
    let job = source_repair_definition(rt.host(), &source)?;
    let proof =
        authenticate_publication_chain(rt, &source, task, &state, &job, false, lineage.as_deref())?;
    let url = proof
        .url
        .as_deref()
        .ok_or_else(|| refuse("publication PR URL missing"))?;
    task_pr_association(task, &proof.number, url)?;
    let rules = rt.base().completion_hold_rules();
    if check_hold
        && !rules.is_empty()
        && let Some(hold) = orbit_engine::candidate_commit_completion_hold(
            rt.base().env(),
            rules,
            task,
            &rt.base().paths().repo_root,
            &proof.base_sha,
            &proof.head,
            run_id,
        )?
    {
        return Err(refuse(hold.summary()));
    }
    Ok(Some(proof))
}

/// Observe only the exact native execution the task names. A local row
/// with a foreign run's id never grants publication authority.
pub(crate) fn desktop_native_publication_proof(
    rt: &Run,
    task: &Task,
) -> Result<NativePublicationProof, OrbitError> {
    let run_id = task
        .job_run_id
        .as_deref()
        .ok_or_else(|| refuse("native run binding missing"))?;
    let machine = task
        .job_run_machine
        .as_ref()
        .ok_or_else(|| refuse("native machine binding missing"))?;
    if rt.stored().automation_machine_identity() != Some(machine.machine_id.as_str()) {
        return Err(refuse("native machine binding disagrees"));
    }
    let source = show_job_run_observed(rt.stored(), run_id)?;
    if source.run_id != run_id
        || source.state != JobRunState::Success
        || !run_finished_and_owner_stopped(&source)
        || source
            .executed_on
            .as_ref()
            .is_none_or(|origin| origin.machine_id != machine.machine_id)
        || source.input.as_ref().is_some_and(is_claimed_run)
        || rt
            .stored()
            .stores()
            .jobs()
            .local_pull_for_run(run_id)?
            .is_some()
        || !source
            .input
            .as_ref()
            .map(carried_task_ids)
            .unwrap_or_default()
            .contains(&task.id)
    {
        return Err(refuse(
            "native publication requires the task's successful bound run",
        ));
    }
    let state = read_run_state(rt.stored(), run_id)?
        .ok_or_else(|| refuse("native publication checkpoints missing"))?;
    if state.run_id != run_id || state.job_id != source.job_id {
        return Err(refuse("native publication checkpoint identity disagrees"));
    }
    let job = source_repair_definition(rt.host(), &source)?;
    for id in [
        "worktree",
        "commit",
        "prepare_branch",
        "sync_base",
        "push",
        "pr_open",
    ] {
        if job.steps.iter().filter(|step| step.id == id).count() != 1
            || !source
                .steps
                .iter()
                .rev()
                .find(|step| step.target_id == id)
                .is_some_and(|step| {
                    step.state == JobRunState::Success
                        && step.target_type == orbit_types::workflow::JobTargetType::Activity
                })
        {
            return Err(refuse(
                "native publication is missing an unambiguous successful host step",
            ));
        }
    }
    authenticate_publication_chain(rt, &source, task, &state, &job, false, None)
}

pub(super) fn authenticate_publication_chain(
    rt: &Run,
    source: &JobRun,
    task: &Task,
    state: &PipelineState,
    job: &JobV2,
    explicit: bool,
    held_retry_lineage: Option<&[String]>,
) -> Result<NativePublicationProof, OrbitError> {
    authenticate_publication_chain_with(
        rt,
        source,
        task,
        state,
        job,
        PublicationReads {
            explicit,
            held_retry_lineage,
            history: None,
            observational: false,
        },
    )
}

pub(super) fn authenticate_publication_chain_with(
    rt: &Run,
    source: &JobRun,
    task: &Task,
    state: &PipelineState,
    job: &JobV2,
    reads: PublicationReads<'_>,
) -> Result<NativePublicationProof, OrbitError> {
    let PublicationReads {
        explicit,
        held_retry_lineage,
        history,
        observational,
    } = reads;
    let source_id = source.run_id.as_str();
    let owner_id = held_retry_lineage
        .and_then(|lineage| lineage.first())
        .map(String::as_str)
        .unwrap_or(source_id);
    let task_id = task.id.as_str();
    let checkpoint = |id: &str, action: &str| authenticated_checkpoint(job, state, id, action);
    let worktree = checkpoint("worktree", "worktree_setup")?;
    let push = checkpoint("push", "git_push")?;
    let failed_open = explicit
        && source.state == JobRunState::Failed
        && source
            .input
            .as_ref()
            .is_some_and(|i| i.get(SOURCE_REPAIR_KEY).is_some())
        && state.pipeline.get("pr_open").is_none_or(Value::is_null);
    if failed_open {
        let failed = job.steps.iter().enumerate().any(|(index, step)| {
            step.id == "pr_open"
                && state.step_states.get(&(index as u32)) == Some(&JobRunState::Failed)
                && matches!(
                    &step.body,
                    JobV2StepBody::Target(t) if t.activity_name.as_deref() == Some("pr_open")
                        && t.spec.deterministic_action() == Some("pr_open")
                )
        });
        if !failed {
            return Err(refuse(
                "missing successful PR checkpoint requires an authenticated failed pr_open attempt",
            ));
        }
    }
    let pr = if failed_open {
        None
    } else {
        Some(checkpoint("pr_open", "pr_open")?)
    };
    let sync = checkpoint("sync_base", "git_rebase")?;
    let prepared = checkpoint("prepare_branch", "pr_prepare")?;
    let adopted = if source
        .input
        .as_ref()
        .is_some_and(|input| input.get(SOURCE_REPAIR_KEY).is_some())
    {
        Some(source_repair_adopted_binding_with(
            rt.host(),
            source,
            task,
            worktree,
            checkpoint("resume_candidate", "candidate_resume")?,
            history,
        )?)
    } else {
        read_owner_publication_binding_with(rt.host(), owner_id, false, observational, history)?
    };
    // Setup precedes adoption and keeps its per-run branch. Only the
    // authenticated operator continuation may replace that branch identity.
    let branch = match &adopted {
        Some(binding) => binding.branch.as_str(),
        None => field(worktree, "head_ref")?,
    };
    let pushed = field(push, "local_sha")?;
    let synced = field(sync, "head_sha")?;
    let base_sha = field(sync, "base_sha")?;
    let implementation = publication::ValidationEvidence {
        runtime: rt.stored(),
        run_id: owner_id,
        task_id,
        base: base_sha,
        branch,
    }
    .implementation_head(job, state, &checkpoint, (synced, pushed))?;
    let history = task::given_or_read_history(rt.stored(), task_id, history)?;
    let head = publication::published_head(
        job,
        state,
        &checkpoint,
        source.state,
        (implementation, push),
        publication::ReviewBinding::new(
            branch,
            base_sha,
            &host_validation_gates(rt).gates.required_validation_commands,
            &history,
        ),
        &rt.base().paths().repo_root,
    )?;
    let base_branch = field(sync, "base")?;
    let number = match pr {
        Some(pr) => field(pr, "pr_number")?,
        None => adopted
            .as_ref()
            .ok_or_else(|| refuse("failed publication lacks original operator admission"))?
            .pull_request
            .as_str(),
    };
    // Orbit's own auto-fix may have published repaired heads on this
    // pull request after the source's push. Follow the chain the source
    // recorded; any other move of the branch is still refused below.
    let single_source = [source_id.to_string()];
    let push_lineage = held_retry_lineage.unwrap_or(&single_source);
    let chain = pr_auto_fix_head_chain(&history, number, head, |run_id| {
        push_lineage.iter().any(|id| id == run_id)
    })?;
    let head = chain.last().map_or(head, String::as_str);
    // An incomplete before-landing review's failure handoff may have
    // pushed the reviewer's commit onto that head [ORB-25671]. Follow
    // only the push its own receipt attests; the remote, the pull request
    // and the retained branch are still bound to that exact head below.
    let head = publication::incomplete_review_pushed_head(
        job,
        state,
        (source_id, task),
        branch,
        head,
        &rt.base().paths().repo_root,
    )?
    .unwrap_or(head);
    let prepared_base = field(prepared, "base_sha")?;
    let recovered_base = if prepared_base != base_sha {
        if let Some(recovery) = state.rebase_recovery_checkpoints.get("sync_base") {
            recovery["target_base_sha"] == prepared_base
                && recovery["head_sha_before"] == prepared["head_sha"]
                && completion::certified_sync_recovery(
                    &rt.base().global_root(),
                    source_id,
                    task_id,
                    recovery,
                    sync,
                    worktree,
                )?
        } else {
            false
        }
    } else {
        true
    };
    if adopted.as_ref().is_some_and(|binding| {
        binding.pull_request != number
            || binding.base_branch != base_branch
            || prepared.get("remote_sha").and_then(Value::as_str) != Some(binding.head_sha.as_str())
            || pr.is_some_and(|pr| {
                pr.get("pr_url").and_then(Value::as_str) != Some(binding.pull_request_url.as_str())
            })
    }) || field(worktree, "job_run_id")? != owner_id
        || field(prepared, "phase")? != "prepare"
        || field(sync, "phase")? != "rebase"
        || field(push, "phase")? != "push"
        || pr.is_some_and(|pr| pr.get("phase").and_then(Value::as_str) != Some("pr_open"))
        || field(prepared, "head")? != branch
        || field(sync, "head")? != branch
        || field(push, "branch")? != branch
        || pr.is_some_and(|pr| pr.get("head").and_then(Value::as_str) != Some(branch))
        || field(prepared, "head_sha")? != field(sync, "head_sha_before")?
        || field(prepared, "base")? != base_branch
        || pr.is_some_and(|pr| pr.get("base").and_then(Value::as_str) != Some(base_branch))
        || !recovered_base
        || pr.is_some_and(|pr| pr.get("base_sha").and_then(Value::as_str) != Some(base_sha))
        || field(prepared, "base_ref")? != field(sync, "base_ref")?
        || pr.is_some_and(|pr| pr.get("base_ref") != sync.get("base_ref"))
        || prepared.get("remote_sha").is_none()
        || prepared.get("remote_sha") != sync.get("remote_sha_before")
        || push.get("remote_sha_before").is_none()
        || (push.get("remote_sha_before") != sync.get("remote_sha_before")
            && push.get("remote_sha_before").and_then(Value::as_str) != Some(pushed))
    {
        return Err(refuse("task, source branch and published PR disagree"));
    }
    checkpoint("commit", "git_commit")?;
    let before = field(prepared, "head_sha")?;
    // A held completion retry whose own final recovery republished the
    // owner's pull request ([`republished_by_own_recovery`]) replaced the
    // head the owner's chain authenticates, advanced through the lineage's
    // auto-fix pushes [ORB-34198]. That head anchors the retry's chain.
    let republished_from = match held_retry_lineage
        .and_then(|lineage| lineage.first())
        .filter(|owner| **owner != source_id)
    {
        Some(owner_id) => {
            let owner_state = read_run_state(rt.stored(), owner_id)?
                .ok_or_else(|| refuse("checkpoint owner state is missing"))?;
            if republished_by_own_recovery(state, &owner_state, source_id, task_id) {
                let owner = get_job_run_backend(rt.stored(), owner_id)?
                    .ok_or_else(|| refuse("checkpoint owner is missing"))?;
                let owner_job = source_repair_definition(rt.host(), &owner)?;
                let parent = authenticate_publication_chain_with(
                    rt,
                    &owner,
                    task,
                    &owner_state,
                    &owner_job,
                    PublicationReads {
                        explicit: false,
                        held_retry_lineage,
                        history: Some(&history),
                        observational,
                    },
                )?
                .head;
                require_republished_over(
                    state,
                    prepared,
                    &parent,
                    before,
                    &rt.base().paths().repo_root,
                )?;
                Some(parent)
            } else {
                None
            }
        }
        None => None,
    };
    let commit = observe_task_delivery(rt, task_id, Some(source_id))?.commit;
    if !matches!(
        commit.status,
        CommitObservationStatus::Committed | CommitObservationStatus::AlreadyCommitted
    ) || (commit.head_sha.is_none() && republished_from.is_none())
        || commit.base_sha.as_deref() != Some(field(worktree, "base_sha")?)
    {
        return Err(refuse("source has no authenticated host commit"));
    }
    // A republishing retry's own commit step found the repair already
    // committed on Orbit's published head: that head anchors its chain.
    let committed = republished_from
        .as_deref()
        .or(commit.head_sha.as_deref())
        .ok_or_else(|| refuse("commit head missing"))?;
    let repo = &rt.base().paths().repo_root;
    for sha in [synced, pushed, head, base_sha, committed] {
        if !observation::is_exact_sha(sha) || !observation::resolves_to_commit(repo, sha)? {
            return Err(refuse(
                "candidate/base/commit object is unavailable or inexact",
            ));
        }
    }
    // The host may rebase a commit: Git ancestry across that rewrite is
    // intentionally absent. Authenticate the entire successful host chain
    // rather than treating a caller's after-head as provenance.
    if !observation::resolves_to_commit(repo, before)?
        || !observation::is_git_ancestor(repo, committed, before)?
        || !observation::is_git_ancestor(repo, base_sha, synced)?
        || sync.get("rewritten").and_then(Value::as_bool) != Some(before != synced)
        || (before != synced
            && prepared.get("sync_required").and_then(Value::as_bool) != Some(true))
    {
        return Err(refuse(
            "authenticated prepare/rebase commit chain is inconsistent",
        ));
    }
    // The source's own certified base chases may have carried the retained
    // branch past `head` without publishing it. Binding still checks the
    // remote and the pull request against `head` exactly.
    let certified_tip = certified_rebase_tip(rt.stored(), source_id, state, head)?;
    let completion_repair_tip = publication::unpublished_completion_repair_tip(
        job,
        state,
        source.state,
        branch,
        base_branch,
        head,
        &rt.base().paths().repo_root,
    )?;
    let preserved_review_tip = publication::preserved_landing_review_head(
        job,
        state,
        (source_id, task),
        head,
        &rt.base().paths().repo_root,
    )?;
    Ok(NativePublicationProof {
        branch: branch.into(),
        head: head.into(),
        publisher: source_id.into(),
        replaced_head: republished_from
            .as_deref()
            .or_else(|| adopted.as_ref().map(|binding| binding.head_sha.as_str()))
            .filter(|previous| *previous != head)
            .or_else(|| (pushed != head).then_some(pushed))
            .map(str::to_owned),
        base_sha: base_sha.into(),
        base_branch: base_branch.into(),
        number: number.into(),
        url: pr
            .map(|pr| field(pr, "pr_url").map(String::from))
            .transpose()?,
        adopted,
        certified_tip,
        completion_repair_tip,
        preserved_review_tip,
    })
}

fn completion_mutation_requires_publication_checkpoint(
    entry: &TaskHistoryEntry,
    run_id: &str,
) -> bool {
    entry.by == "system"
        && entry.event == orbit_types::workflow::PR_COMPLETION_MUTATION_STARTED_EVENT
        && entry
            .note
            .as_deref()
            .and_then(|note| serde_json::from_str::<Value>(note).ok())
            .is_some_and(|note| {
                note["run_id"] == run_id
                    && matches!(
                        note["operation"].as_str(),
                        Some("rebase" | "base_refresh_merge")
                    )
            })
}

/// Refuse unless a held completion retry's republication replaced exactly
/// `parent`, the head Orbit last published on the pull request, and its
/// prepared head `before` descends from it through the recovery's recorded
/// repair commit.
fn require_republished_over(
    state: &PipelineState,
    prepared: &Value,
    parent: &str,
    before: &str,
    repo: &std::path::Path,
) -> Result<(), OrbitError> {
    let repair_binds = state
        .final_recovery
        .as_ref()
        .and_then(|receipt| receipt.repair_commit.as_ref())
        .is_none_or(|repair| repair.head_sha_before == parent && repair.head_sha == before);
    if prepared.get("remote_sha").and_then(Value::as_str) != Some(parent)
        || !repair_binds
        || !observation::is_git_ancestor(repo, parent, before)?
    {
        return Err(refuse(
            "held completion retry republished over a head Orbit did not publish",
        ));
    }
    Ok(())
}
