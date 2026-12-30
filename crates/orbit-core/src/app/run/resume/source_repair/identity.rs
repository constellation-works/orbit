//! Fresh provider and Git identity shared by the two publication provenance paths.

use super::*;
use crate::app::run::get_job_run_backend;
use crate::app::run::read_run_state;
use crate::app::task::get_task_history;
use crate::app::task::observe_pull_request_status;
use crate::app::task::pull_request_unreadable;
use crate::app::task::read_pull_request_status;
use crate::runtime::Host;
use crate::runtime::Run;

pub(super) struct PublicationIdentity<'a> {
    pub(super) branch: &'a str,
    pub(super) head: &'a str,
    pub(super) base_sha: &'a str,
    pub(super) base_branch: &'a str,
    pub(super) number: &'a str,
    pub(super) allow_missing_branch: bool,
    /// Explicit operator source repair may adopt a remote PR head that is
    /// provably only a clean merge of `head` and an advancing commit on
    /// `origin/<base_branch>`. Non-explicit paths keep exact-head equality.
    pub(super) allow_base_only_merge: bool,
    /// The unpublished tip the source's certified chases carried `head` to:
    /// the only other local branch tip binding accepts.
    pub(super) certified_tip: Option<&'a super::certified_rebase::CertifiedRebaseTip>,
    /// An unpublished local completion-repair commit awaiting re-review.
    pub(super) completion_repair_tip: Option<&'a super::publication::CompletionRepairTip>,
    /// The preserved non-accept before-landing reviewer commit on a durable ref.
    pub(super) preserved_review_tip: Option<&'a super::publication::PreservedReviewTip>,
}

pub(super) fn bind_source_publication_with(
    rt: &Run,
    source: JobRun,
    task: Task,
    state: PipelineState,
    definition: JobV2,
    identity: PublicationIdentity<'_>,
    observational: bool,
) -> Result<(JobRun, Task, SourceRepairBinding), OrbitError> {
    let PublicationIdentity {
        branch,
        head,
        base_sha,
        base_branch,
        number,
        allow_missing_branch,
        allow_base_only_merge,
        certified_tip,
        completion_repair_tip,
        preserved_review_tip,
    } = identity;
    let repo = &rt.base().paths().repo_root;
    for sha in [head, base_sha] {
        if !observation::is_exact_sha(sha) || !observation::resolves_to_commit(repo, sha)? {
            return Err(refuse("candidate/base object unavailable or inexact"));
        }
    }
    let local_ref = format!("refs/heads/{branch}");
    let local_lookup =
        git2::Repository::open(repo).and_then(|r| r.find_reference(&local_ref).map(|r| r.target()));
    let raw_tip = local_lookup
        .as_ref()
        .ok()
        .copied()
        .flatten()
        .map(|oid| oid.to_string());
    let held_same_tree_tip = raw_tip
        .as_deref()
        .filter(|tip| *tip != head)
        .filter(|tip| same_tree(repo, tip, head))
        .is_some_and(|tip| {
            held_commit_explains_tip_with(rt.host(), &task.id, &source.run_id, tip, observational)
                .unwrap_or(false)
        });
    let conflict = match raw_tip.as_deref() {
        Some(tip) if tip != head && !held_same_tree_tip => {
            super::adoption_conflict::adoption_conflict_explains_tip_with(
                rt.host(),
                &task,
                &source,
                branch,
                head,
                tip,
            )?
        }
        _ => None,
    };
    // [ORB-42769] A resume held on its footprint before any commit left the
    // branch at its own base: it renamed its unedited run branch there. That
    // tip carries nothing. A completion repair is still required to match
    // the earlier adoption's exact candidate and the publisher's checkpoint.
    let expected_candidate = completion_repair_tip.map_or(head, |tip| tip.head.as_str());
    let held_resume_tip = raw_tip.as_deref().filter(|tip| {
        *tip != head
            && !held_same_tree_tip
            && conflict.is_none()
            && certified_tip.is_none()
            && preserved_review_tip.is_none()
            && held_resume_left_tip_with(
                rt.host(),
                &task.id,
                &source.run_id,
                (branch, head, expected_candidate),
                tip,
                observational,
            )
            .unwrap_or(false)
    });
    let held_resume_tip = held_resume_tip.map(str::to_string);
    let remote_read_failure = if observational {
        observation::RemoteReadFailure::Operational
    } else {
        observation::RemoteReadFailure::Refusal
    };
    let read_remote_head = || -> Result<Option<String>, OrbitError> {
        Ok(
            observation::read_remote_branch_head(repo, branch, remote_read_failure)?
                .split_whitespace()
                .next()
                .map(str::to_string),
        )
    };
    // [ORB-24993] A footprint-held resume recommits the published patch on
    // its adopted branch: the retained tip may be a different commit with
    // the identical tree (same content, different timestamp) created by
    // that held run. That is not a move when a held run that adopted this
    // source proves the tip with its own `commit` checkpoint; the remote
    // and PR stay bound to P below. Anything else keeps the refusal, so an
    // empty or divergent commit still refuses.
    // A `blocked_adoption_conflict` successor likewise moved the local branch
    // onto its immutable worktree base and left conflict markers uncommitted
    // without advancing `origin` or the open PR.
    let (candidate_head, completion_repair, preserved_review, pre_authenticated_merge) =
        if let Some((run_id, adopted)) = conflict {
            // The failed repair's own handoff reconstructs its prior binding.
            // For the original publisher retain only a tip it attests itself.
            let chase = certified_tip.filter(|tip| tip.head == adopted);
            let completion = completion_repair_tip.filter(|tip| tip.head == adopted);
            let review = preserved_review_tip.filter(|tip| tip.head == adopted);
            if run_id != source.run_id
                && adopted != head
                && chase.is_none()
                && completion.is_none()
                && review.is_none()
            {
                return Err(refuse_operator_decision(format!(
                    "the conflicting adoption retained a different candidate. Inspect run {run_id} with source repair"
                )));
            }
            (chase, completion, review, None)
        } else if held_resume_tip.is_some() {
            (None, completion_repair_tip, None, None)
        } else if held_same_tree_tip {
            (None, None, None, None)
        } else {
            match &local_lookup {
                Ok(Some(oid)) if oid.to_string() == head => {
                    (None, None, preserved_review_tip, None)
                }
                // The published head P stays the remote and PR identity below;
                // the local tip T is adopted only as the end of the source's
                // certified chase chain from P, and only while it still contains
                // the base the last chase landed it on.
                Ok(Some(oid)) if certified_tip.is_some_and(|tip| oid.to_string() == tip.head) => {
                    (certified_tip, None, None, None)
                }
                // An unpublished local completion repair (auto-fix check repair
                // or conflict rebase) validated before re-review left the local
                // branch on its attested repair commit while origin and PR stay at P.
                Ok(Some(oid))
                    if completion_repair_tip.is_some_and(|tip| oid.to_string() == tip.head) =>
                {
                    (None, completion_repair_tip, None, None)
                }
                Ok(Some(oid))
                    if preserved_review_tip.is_some_and(|tip| oid.to_string() == tip.head) =>
                {
                    (None, None, preserved_review_tip, None)
                }
                Err(error) if allow_missing_branch && error.code() == git2::ErrorCode::NotFound => {
                    (None, None, preserved_review_tip, None)
                }
                Ok(Some(oid))
                    if allow_base_only_merge
                        && certified_tip.is_none()
                        && completion_repair_tip.is_none()
                        && preserved_review_tip.is_none() =>
                {
                    let local_sha = oid.to_string();
                    let remote_head = read_remote_head().ok().flatten();
                    if remote_head.as_deref() == Some(local_sha.as_str()) {
                        let history = get_task_history(rt.stored(), &task.id)?;
                        let proof = base_only_merge::authenticate_base_only_merge(
                            repo,
                            &source,
                            &task,
                            &state,
                            &history,
                            &base_only_merge::BaseOnlyMergeCandidate {
                                branch,
                                published_head: head,
                                base_sha,
                                base_branch,
                                remote_head: &local_sha,
                            },
                        )?;
                        (None, None, None, Some((local_sha, proof)))
                    } else {
                        return Err(refuse_operator_decision("retained local branch moved"));
                    }
                }
                _ => return Err(refuse_operator_decision("retained local branch moved")),
            }
        };
    if let Some(tip) = candidate_head
        && (!observation::resolves_to_commit(repo, &tip.head)?
            || !observation::is_git_ancestor(repo, &tip.target_base, &tip.head)?)
    {
        return Err(refuse_operator_decision("retained local branch moved"));
    }
    if let Some(tip) = completion_repair
        && (!observation::resolves_to_commit(repo, &tip.head)?
            || !observation::is_git_ancestor(repo, &tip.ancestor, &tip.head)?)
    {
        return Err(refuse_operator_decision("retained local branch moved"));
    }
    if let Some(tip) = preserved_review
        && (!observation::resolves_to_commit(repo, &tip.head)?
            || !observation::is_git_ancestor(repo, head, &tip.head)?)
    {
        return Err(refuse_operator_decision("retained local branch moved"));
    }
    let (effective_head, base_only_merge) = match pre_authenticated_merge {
        Some((merge_head, proof)) => (merge_head, Some(proof)),
        None => {
            let remote_head = read_remote_head()?;
            if remote_head.as_deref() == Some(head) {
                (head.to_string(), None)
            } else if allow_base_only_merge
                && candidate_head.is_none()
                && completion_repair.is_none()
                && preserved_review.is_none()
                && let Some(remote_head) = remote_head
            {
                let history = get_task_history(rt.stored(), &task.id)?;
                let proof = base_only_merge::authenticate_base_only_merge(
                    repo,
                    &source,
                    &task,
                    &state,
                    &history,
                    &base_only_merge::BaseOnlyMergeCandidate {
                        branch,
                        published_head: head,
                        base_sha,
                        base_branch,
                        remote_head: &remote_head,
                    },
                )?;
                (remote_head, Some(proof))
            } else {
                return Err(refuse("published branch lease drifted or disappeared"));
            }
        }
    };
    let remote_url = git2::Repository::open(repo)
        .and_then(|repo| repo.config()?.get_string("remote.origin.url"))
        .map_err(|e| refuse(format!("origin configuration unreadable: {e}")))?;
    let identity = orbit_types::workspace::git_remote_identity(&remote_url)
        .map_err(|e| refuse(e.to_string()))?;
    let repository = identity
        .strip_prefix("github.com/")
        .ok_or_else(|| refuse("source repair requires an exact GitHub origin identity"))?
        .to_string();
    let url = format!("https://github.com/{repository}/pull/{number}");
    task_pr_association(&task, number, &url)?;
    let status = if observational {
        // A verdict-bound read: a provider that could not answer is not an
        // answer about the candidate.
        observe_pull_request_status(rt, number).map_err(|error| {
            // A typed read throttle (a local quota refusal, a provider
            // rate limit) is an answer about the host's budget, not about the
            // pull request: it keeps its retry evidence.
            if error.private_vcs_failure().is_some_and(|failure| {
                failure.class == orbit_common::PrivateVcsFailureClass::Other
                    && failure.read_throttle.is_none()
            }) {
                pull_request_unreadable(number, &error)
            } else {
                error
            }
        })?
    } else {
        read_pull_request_status(rt, number)?
    };
    if status.url.as_deref() != Some(&url)
        || status.number.map(|n| n.to_string()).as_deref() != Some(number)
        || status.state.as_deref() != Some("OPEN")
        || status.head_branch.as_deref() != Some(branch)
        || status.head_sha.as_deref() != Some(effective_head.as_str())
        || status.base_branch.as_deref() != Some(base_branch)
        || !status.merge_absence_confirmed()
        || status.merge_commit.is_some()
        || status.merged_at.is_some()
        || status.auto_merge_enabled != Some(false)
    {
        return Err(refuse(
            "provider PR identity changed, closed/merged, or automatic merge intent is uncertain; inspect it explicitly",
        ));
    }
    let candidate_head_sha = if base_only_merge.is_some() {
        Some(head.to_string())
    } else {
        candidate_head
            .map(|tip| tip.head.clone())
            .or_else(|| completion_repair.map(|tip| tip.head.clone()))
            .or_else(|| preserved_review.map(|tip| tip.head.clone()))
    };
    let binding = SourceRepairBinding {
        schema_version: 1,
        workspace_id: rt.base().workspace_id()?,
        task_id: task.id.clone(),
        source_run_id: source.run_id.clone(),
        machine_id: rt
            .stored()
            .automation_machine_identity()
            .ok_or_else(|| refuse("local identity missing"))?
            .into(),
        source_digest: run_evidence_digest(&source, &state, &definition)?,
        task_digest: task_digest(&task)?,
        repository,
        remote_url,
        branch: branch.into(),
        pull_request: number.into(),
        pull_request_url: url,
        head_sha: effective_head,
        base_sha: base_sha.into(),
        base_branch: base_branch.into(),
        superseded: None,
        checkpoint_owner: None,
        candidate_head_sha,
        candidate_ref: preserved_review.map(|tip| tip.durable_ref.clone()),
        retained_patch: None,
        base_only_merge,
        held_resume_tip,
    };
    Ok((source, task, binding))
}

/// Whether a footprint-held run that adopted `source_id` proves `tip` with
/// its own `commit` checkpoint: the held resume recommitted the published
/// patch, so the retained branch names a different commit with the same
/// content. Anything else (an empty or divergent manual commit, another
/// run's work) answers `false` and keeps the ordinary refusal.
fn held_commit_explains_tip_with(
    rt: &Host,
    task_id: &str,
    source_id: &str,
    tip: &str,
    observational: bool,
) -> Result<bool, OrbitError> {
    for run_id in recent_delivery_ids(rt, task_id)? {
        let Some(run) = get_job_run_backend(rt.stored(), &run_id)? else {
            continue;
        };
        if !super::published_owner::footprint_held(&run) {
            continue;
        }
        if footprint_held_adopted_source_with(rt, &run, observational)?.as_deref()
            != Some(source_id)
        {
            continue;
        }
        let Ok(Some(state)) = read_run_state(rt.stored(), &run.run_id) else {
            continue;
        };
        if state
            .pipeline
            .get("commit")
            .and_then(|c| c.get("commit_sha"))
            .and_then(|v| v.as_str())
            == Some(tip)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The ids of the task's recent delivery runs, newest first. The filtered list
/// omits the steps `footprint_held` judges, so callers reload each run in full,
/// as `predecessor()` does.
fn recent_delivery_ids(rt: &Host, task_id: &str) -> Result<Vec<String>, OrbitError> {
    let listed = rt.stored().stores().jobs().list_job_runs_filtered(
        &orbit_store::contract::JobRunQuery {
            job_id: Some(orbit_types::workflow::TASK_PR_PIPELINE_JOB.into()),
            task_id: Some(task_id.into()),
            limit: Some(super::successor::SUCCESSOR_CHAIN_WINDOW),
            include_steps: false,
            ..Default::default()
        },
    )?;
    Ok(listed.into_iter().map(|run| run.run_id).collect())
}

/// Whether `tip` is the worktree base of a footprint-held resume that adopted
/// the publication `source_id` made on `branch` at `head`. That resume's
/// adoption must still authenticate and have taken the same candidate,
/// and the run must have recorded no commit, push or pull request.
/// Anything unproven answers `false`, so the caller keeps its refusal.
fn held_resume_left_tip_with(
    rt: &Host,
    task_id: &str,
    source_id: &str,
    (branch, head, candidate): (&str, &str, &str),
    tip: &str,
    observational: bool,
) -> Result<bool, OrbitError> {
    for run_id in recent_delivery_ids(rt, task_id)? {
        let Some(run) = get_job_run_backend(rt.stored(), &run_id)? else {
            continue;
        };
        let Some(adoption) = footprint_held_adoption(rt, &run, observational)? else {
            continue;
        };
        if adoption.source_run_id != source_id
            || adoption.branch != branch
            || adoption.head_sha != head
            || adoption.candidate_head() != candidate
            || adoption.candidate_ref.is_some()
        {
            continue;
        }
        let Some(state) = read_run_state(rt.stored(), &run.run_id)? else {
            continue;
        };
        if state.pipeline.get("commit").is_some_and(|v| !v.is_null()) {
            continue;
        }
        let definition = source_repair_definition(rt, &run)?;
        if observation::authenticated_checkpoint(&definition, &state, "worktree", "worktree_setup")
            .is_ok_and(|worktree| worktree["base_sha"] == tip)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether two commits name the identical tree (same content). A recommitted
/// patch (same parent, same tree, same message, different timestamp) names a
/// different commit with the same tree; that is not a branch move. Any Git
/// failure answers `false` so the caller keeps its original refusal.
fn same_tree(repo: &std::path::Path, a: &str, b: &str) -> bool {
    let tree = |sha: &str| {
        observation::read_git_observation(repo, &["rev-parse", &format!("{sha}^{{tree}}")], false)
            .ok()
    };
    match (tree(a), tree(b)) {
        (Some(ta), Some(tb)) => !ta.is_empty() && ta == tb,
        _ => false,
    }
}
