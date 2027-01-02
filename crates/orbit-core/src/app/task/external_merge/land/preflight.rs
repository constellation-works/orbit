//! Land one task, and what is checked before its merge is requested.

use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{ObservedEvidence, PostHandoffEvidence, UnmetCriteriaReport};

use super::merge::merge_delivery_pull_request;
use super::model::{
    DeliveryMergePin, LAND_TOOL_MERGE_STEP, OpenDelivery, TaskPullRequestLanding, landing_refused,
};
use crate::app::port::TaskJob;
use crate::app::port::TaskWorkspaceAuto;
use crate::app::task;
use crate::app::task::external_merge::candidate::{
    Candidate, SettlementStage, delivers_candidate, landing_checks_required,
    recorded_pull_requests, settlement_authors, settlement_candidate,
};
use crate::app::task::external_merge::entry::settle_externally_merged_task_as;
use crate::app::task::external_merge::{PullRequestMergeAttribution, interrupted, waiting};
use crate::app::task::{TaskPublicationPort, TaskRunReadPort, TaskWorkspaceAutoPort};
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::task_pr_forge::HandoffLandingPullRequest;

/// The PRs Orbit recorded for `task` that are still open.
pub(crate) fn open_recorded_pull_requests(rt: &Host, task: &Task) -> Result<Vec<u64>, OrbitError> {
    let recorded = recorded_pull_requests(rt.stored(), task);
    if recorded.is_empty() {
        return Ok(Vec::new());
    }
    let repo_root = rt.base().paths().repo_root.clone();
    let forge = rt.task_pr_forge();
    let mut open = Vec::new();
    for number in recorded {
        if forge.open_pull_request(&repo_root, number)?.is_some() {
            open.push(number);
        }
    }
    Ok(open)
}

/// Merge the delivery PR of the `review` task `id` and settle the task. A
/// refusal, by Orbit or the forge, is a [`OrbitError::PolicyDenied`] starting
/// with `TASK_LANDING_REFUSED`; any other error leaves the outcome unknown.
pub fn land_task_pull_request(
    rt: &Run,
    id: &str,
    actor: Option<&str>,
) -> Result<TaskPullRequestLanding, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    let task = task::get_task(rt.stored(), id)?;
    if task.status != TaskStatus::Review {
        return Err(landing_refused(
            id,
            format_args!("it is '{}'; only a task in review lands", task.status),
        ));
    }
    let landing = waiting::land_waiting_delivery(rt, &task).map_err(|error| match error {
        OrbitError::InvalidInput(reason) => landing_refused(id, reason),
        error => error,
    })?;
    if let Some(landing) = landing {
        return Ok(landing);
    }
    let task = if interrupted::reconcile_completion_owner(rt, &task)? {
        task::get_task(rt.stored(), id)?
    } else {
        task
    };
    let carried = TaskWorkspaceAuto(rt.stored()).live_leaf_task_ids()?;
    // A partial owed to the required checks or the merge does not refuse:
    // this call checks both before it settles.
    let anticipated = anticipated_landing_evidence(&task::get_task_history(rt.stored(), id)?);
    let candidate =
        settlement_candidate(rt, task, &carried, &anticipated, SettlementStage::PreMerge)
            .map_err(|reason| landing_refused(id, reason))?;
    if let Some(handoff) = &candidate.revoked {
        return Err(landing_refused(id, handoff.handoff_landing_refusal()));
    }
    task::ensure_mutation_proposals_applied(rt.stored(), &candidate.task)
        .map_err(|error| landing_refused(id, error))?;

    let (number, expected_base) = match open_delivery_pull_request(rt.host(), &candidate)? {
        OpenDelivery::One {
            number,
            target_branch,
        } => (number, target_branch),
        OpenDelivery::Several(numbers) => {
            return Err(landing_refused(
                id,
                format_args!("it has several open delivery pull requests: {numbers:?}"),
            ));
        }
        OpenDelivery::None => {
            // Nothing is open: a merge this call lost the reply of, or one made
            // outside Orbit, settles here; otherwise this names why not.
            let settled = settle_externally_merged_task_as(rt, id, actor, None).map_err(
                |error| match error {
                    OrbitError::InvalidInput(reason) => landing_refused(id, reason),
                    error => error,
                },
            )?;
            return Ok(TaskPullRequestLanding {
                task_id: settled.task_id,
                pull_request: settled.pr_number,
                merge_commit: settled.merge_commit,
                status: TaskStatus::Done,
                settlement_pending: None,
            });
        }
    };
    if waiting::manual_merge_pending(rt, &candidate.task)? {
        return Err(landing_refused(
            id,
            "an earlier operator merge may still be in flight; check its outcome before retrying",
        ));
    }
    let publication = TaskJob(rt).stopped_publication_identity(&candidate.task)?;
    if candidate.interrupted_completion && publication.is_none() {
        return Err(landing_refused(
            id,
            "the stopped run's publication could not be authenticated",
        ));
    }
    let replacement = publication
        .as_ref()
        .is_some_and(|proof| proof.replaced_head.is_some());
    // The operator's own link approves the head it names, which answers a rule.
    let approved_head = candidate
        .manual_link
        .as_ref()
        .filter(|linked| linked.by_the_operator && linked.link.pull_request == number)
        .map(|linked| linked.link.head_sha.clone());
    let hold_before_merge =
        |head: &str| refuse_held_delivery(rt, id, &expected_base, head, approved_head.as_deref());
    let landed = merge_delivery_pull_request(
        rt,
        id,
        number,
        DeliveryMergePin {
            // The stopped publication is judged in `merge_delivery_pull_request`:
            // the published head, or its verified clean base refresh, is accepted
            // there and the merge names the head it read. Pinning the published
            // head here would refuse that refresh.
            head: None,
            head_branch: None,
            url: publication.as_ref().and_then(|proof| proof.url.as_deref()),
            base: &expected_base,
            publication: publication.as_ref(),
            delivery_run: publication
                .as_ref()
                .map(|proof| proof.publisher.as_str())
                .or(candidate.task.job_run_id.as_deref()),
        },
        replacement,
        &PullRequestMergeAttribution {
            run_id: None,
            step: LAND_TOOL_MERGE_STEP,
            task_id: Some(id),
        },
        hold_before_merge,
    )?
    .into_merge(id, number)?;
    // The work has landed, so a settlement that fails now is not a failed
    // landing: the owner's settlement pass reads the same merge.
    let settlement_pending = settle_externally_merged_task_as(rt, id, actor, Some(&landed))
        .err()
        .map(|error| error.to_string());
    Ok(TaskPullRequestLanding {
        task_id: id.to_string(),
        pull_request: landed.pr_number,
        merge_commit: landed.merge_commit,
        status: if settlement_pending.is_none() {
            TaskStatus::Done
        } else {
            TaskStatus::Review
        },
        settlement_pending,
    })
}

/// Candidate selection can defer judgement until the merge path has the
/// current PR head. These observations are never persisted or used to settle.
pub(in crate::app::task::external_merge) fn anticipated_landing_evidence(
    history: &[TaskHistoryEntry],
) -> Vec<ObservedEvidence> {
    let mut anticipated = vec![landing_checks_required()];
    if let Ok(Some(report)) = UnmetCriteriaReport::current_unmet(history) {
        let mut deferred = ObservedEvidence::new(PostHandoffEvidence::BubblewrapTests, "");
        deferred.bubblewrap_tests = report
            .criteria
            .into_iter()
            .flat_map(|entry| entry.bubblewrap_tests)
            .collect();
        if !deferred.bubblewrap_tests.is_empty() {
            anticipated.push(deferred);
        }
    }
    anticipated
}

/// Refuse anything that would prevent a blocked handoff from settling after merge.
pub(crate) fn preflight_handoff_landing(
    rt: &Run,
    task: &Task,
    pull: &HandoffLandingPullRequest,
) -> Result<(), OrbitError> {
    let candidate = settlement_candidate(
        rt,
        task.clone(),
        &TaskWorkspaceAuto(rt.stored()).live_leaf_task_ids()?,
        &[],
        SettlementStage::PreMerge,
    )
    .map_err(|reason| landing_refused(&task.id, reason))?;
    if candidate.revoked.is_some() {
        return Err(landing_refused(
            &task.id,
            "an unsettled handoff claim owns completion",
        ));
    }
    let pr = &pull.blockers.pull;
    let authors = settlement_authors(rt.host(), &rt.base().paths().repo_root);
    if !candidate.pr_numbers().contains(&pr.number)
        || !orbit_types::task::names_task_delivery_pull_request(
            &rt.base().settings().pr_settings().conventions.branch_name,
            &pr.head_branch,
            &pr.body,
            &task.id,
        )
        || !delivers_candidate(
            rt.stored(),
            &candidate,
            pr.number,
            &pr.author,
            &pull.base_branch,
            &authors,
        )
    {
        return Err(landing_refused(
            &task.id,
            "the handoff pull request is not its delivery into its target branch",
        ));
    }
    task::ensure_mutation_proposals_applied(rt.stored(), task)?;
    task::ensure_resolves_are_workspace_local(rt.stored(), task)?;
    Ok(())
}

/// The candidate's open PRs that may deliver it. An open PR that cannot
/// deliver the task is refused; several that can are reported as
/// [`OpenDelivery::Several`], because the choice is not this call's to make.
pub(in crate::app::task::external_merge) fn open_delivery_pull_request(
    rt: &Host,
    candidate: &Candidate,
) -> Result<OpenDelivery, OrbitError> {
    let id = candidate.task.id.as_str();
    let repo_root = rt.base().paths().repo_root.clone();
    let forge = rt.task_pr_forge();
    let branches = &rt.base().settings().pr_settings().conventions.branch_name;
    let mut open = Vec::new();
    for number in candidate.pr_numbers() {
        if let Some(pull) = forge.open_pull_request(&repo_root, number)? {
            open.push(pull);
        }
    }
    if open.is_empty() {
        return Ok(OpenDelivery::None);
    }
    let authors = settlement_authors(rt, &repo_root);
    let mut delivering = Vec::new();
    for pull in open {
        let base = forge
            .lease_pull_request(&repo_root, &format!("#{}", pull.number))?
            .map(|bound| bound.base_branch);
        let target_branch = base.filter(|base| {
            orbit_types::task::names_task_delivery_pull_request(
                branches,
                &pull.head_branch,
                &pull.body,
                id,
            ) && delivers_candidate(
                rt.stored(),
                candidate,
                pull.number,
                &pull.author,
                base,
                &authors,
            )
        });
        let Some(target_branch) = target_branch else {
            return Err(landing_refused(
                id,
                format_args!(
                    "open pull request #{} is not its delivery into its target branch",
                    pull.number
                ),
            ));
        };
        delivering.push((pull.number, target_branch));
    }
    delivering.sort_unstable_by_key(|(number, _)| *number);
    let mut iter = delivering.into_iter();
    Ok(match (iter.next(), iter.next()) {
        (Some((number, target_branch)), None) => OpenDelivery::One {
            number,
            target_branch,
        },
        (Some((first, _)), Some((second, _))) => OpenDelivery::Several(
            [first, second]
                .into_iter()
                .chain(iter.map(|(number, _)| number))
                .collect(),
        ),
        (None, _) => OpenDelivery::None,
    })
}

/// Refuse a merge of `head` into `base` that would land a task a hold keeps:
/// `id`, or another its newest delivery run carried, since a hold keeps its
/// task open after any merge. `approved_head` is the head the operator's own
/// link of `id` approves. It answers the rules for `id` alone.
pub(in crate::app::task::external_merge) fn refuse_held_delivery(
    rt: &Run,
    id: &str,
    base: &str,
    head: &str,
    approved_head: Option<&str>,
) -> Result<(), OrbitError> {
    let mut delivered = TaskJob(rt)
        .delivery_run_task_ids(id)
        .map_err(|error| orbit_engine::unread_task_refusal(id, &error))?;
    delivered.insert(id.to_string());
    for task_id in &delivered {
        let task = task::get_task(rt.stored(), task_id)
            .map_err(|error| orbit_engine::unread_task_refusal(task_id, &error))?;
        let history = task::get_task_history(rt.stored(), task_id)
            .map_err(|error| orbit_engine::unread_task_refusal(task_id, &error))?;
        let own = task_id == id;
        let refuse = |hold: String| match own {
            true => landing_refused(id, hold),
            false => landing_refused(id, format_args!("it also delivers {task_id}: {hold}")),
        };
        if let Some(hold) = interrupted::standing_hold(&task, &history) {
            return Err(refuse(hold));
        }
        let rules = rt.base().completion_hold_rules();
        if !rules.is_empty()
            && !(own && approved_head == Some(head))
            && let Some(hold) = orbit_engine::candidate_completion_hold(
                rt.base().env(),
                rules,
                &task,
                &rt.base().paths().repo_root,
                base,
                head,
                task.job_run_id.as_deref().unwrap_or_default(),
            )?
        {
            return Err(refuse(hold.summary()));
        }
    }
    Ok(())
}
