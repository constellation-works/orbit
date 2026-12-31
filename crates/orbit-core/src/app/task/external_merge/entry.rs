use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskStatus};
use orbit_types::workflow::ObservedEvidence;
use std::cell::OnceCell;

use super::candidate::{
    SettlementStage, delivery_merge, delivery_merge_checked, delivery_target_branch,
    settlement_candidate, settlement_candidate_with_claims,
};
use super::model::{
    BacklogDelivery, ExternalMergeSettlement, LandedPullRequest, SETTLEABLE_STATUSES,
};
use super::persistence::{record_sweep_refusal, write_settlement_as, write_settlement_checked};
use super::refusal::SweepMergeError;
use super::refusal_log::{KIND_RECORD, KIND_SETTLE, PASS_SETTLE, PassNotices};
use super::{candidate, refusal};
use crate::app::port::TaskJob;
use crate::app::port::TaskWorkspaceAuto;
use crate::app::task;
use crate::app::task::TaskWorkspaceAutoPort;
use crate::app::task::{TaskListFilter, TaskPublicationPort};
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::stored::task_access::list_task_metadata_matching;

/// Settle every task whose delivery PR is among the forge's most recently
/// merged ones (the owner pass; see the module docs). One task that cannot
/// be written is logged and skipped; the others still settle.
pub fn settle_externally_merged_tasks(
    rt: &Run,
) -> Result<Vec<ExternalMergeSettlement>, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    let carried = TaskWorkspaceAuto(rt.stored()).live_leaf_task_ids()?;
    let mut candidates = Vec::new();
    let mut claims_cache = None;
    for status in SETTLEABLE_STATUSES {
        for task in settleable_tasks(rt.stored(), status)? {
            let task = match super::interrupted::reconcile_completion_owner(rt, &task) {
                Ok(true) => task::get_task(rt.stored(), &task.id)?,
                Ok(false) => task,
                Err(error) => {
                    tracing::warn!(
                        target: "orbit.core.external_merge",
                        task_id = %task.id, %error,
                        "could not reconcile interrupted completion ownership"
                    );
                    continue;
                }
            };
            if let Ok(candidate) = settlement_candidate_with_claims(
                rt,
                task,
                &carried,
                &[],
                SettlementStage::PostMergeSweep,
                &mut claims_cache,
            ) {
                candidates.push(candidate);
            }
        }
    }
    let mut notices = PassNotices::open(&rt.base().paths().state_dir, PASS_SETTLE);
    if candidates.is_empty() {
        notices.complete();
        return Ok(Vec::new());
    }

    let repo_root = rt.base().paths().repo_root.clone();
    let forge = rt.host().task_pr_forge();
    let merged = forge.merged_pull_requests(&repo_root)?;
    let authors = OnceCell::new();
    let mut settled = Vec::new();
    for candidate in candidates {
        let outcome =
            delivery_merge_checked(rt, &candidate, &merged, &authors).and_then(|landing| {
                landing
                    .map(|landing| write_settlement_checked(rt, &candidate, &landing))
                    .transpose()
            });
        match outcome {
            Ok(Some(settlement)) => settled.push(settlement),
            Ok(None) => {}
            Err(SweepMergeError::Refused { refusal, error }) => {
                let task_id = candidate.task.id.as_str();
                let reason = error.to_string();
                match record_sweep_refusal(rt.stored(), &candidate.task, &refusal) {
                    Err(record_error) => {
                        if notices.admit(KIND_RECORD, task_id, &record_error.to_string()) {
                            tracing::warn!(
                                target: "orbit.core.external_merge",
                                task_id = %candidate.task.id,
                                error = %record_error,
                                "could not record external-merge settlement refusal"
                            );
                        }
                        if notices.admit(KIND_SETTLE, task_id, &reason) {
                            tracing::warn!(
                                target: "orbit.core.external_merge",
                                task_id = %candidate.task.id,
                                pr = refusal.pull_request,
                                head_sha = %refusal.head_sha,
                                code = refusal.code.as_str(),
                                error = %error,
                                "could not settle a task from its merged delivery pull request"
                            );
                        }
                    }
                    Ok(recorded) => {
                        notices.note_coded(task_id, &reason, recorded);
                        if recorded {
                            tracing::warn!(
                                target: "orbit.core.external_merge",
                                task_id = %candidate.task.id,
                                pr = refusal.pull_request,
                                head_sha = %refusal.head_sha,
                                code = refusal.code.as_str(),
                                error = %error,
                                "could not settle a task from its merged delivery pull request"
                            );
                        }
                    }
                }
            }
            Err(SweepMergeError::Other(error)) => {
                if notices.admit(KIND_SETTLE, candidate.task.id.as_str(), &error.to_string()) {
                    tracing::warn!(
                        target: "orbit.core.external_merge",
                        task_id = %candidate.task.id,
                        error = %error,
                        "could not settle a task from its merged delivery pull request"
                    );
                }
            }
        }
    }
    notices.complete();
    Ok(settled)
}

/// Settle task `id` from its merged delivery PR, reading each PR Orbit
/// recorded for it (the operator command). Refuses, naming why, a task
/// that cannot settle.
pub fn settle_externally_merged_task(
    rt: &Run,
    id: &str,
) -> Result<ExternalMergeSettlement, OrbitError> {
    settle_externally_merged_task_as(rt, id, None, None)
}

/// Like [`settle_externally_merged_task`], recording `actor` in task
/// history instead of the system label (the dashboard passes its own label).
/// A landing passes the specific pull request it just merged together with any
/// head-bound pre-merge evidence; other callers pass `None`.
pub(crate) fn settle_externally_merged_task_as(
    rt: &Run,
    id: &str,
    actor: Option<&str>,
    landed: Option<&LandedPullRequest>,
) -> Result<ExternalMergeSettlement, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    let carried = TaskWorkspaceAuto(rt.stored()).live_leaf_task_ids()?;
    let task = task::get_task(rt.stored(), id)?;
    if let Some(reason) = super::waiting::waiting_merge_reason(rt, &task)? {
        return Err(refusal::refused(id, &reason));
    }
    let task = if super::interrupted::reconcile_completion_owner(rt, &task)? {
        task::get_task(rt.stored(), id)?
    } else {
        task
    };
    let pre_merge = landed
        .map(|landed| landed.pre_merge.as_slice())
        .unwrap_or(&[]);
    let anticipated: Vec<ObservedEvidence> = pre_merge
        .iter()
        .map(|bound| bound.evidence().clone())
        .collect();
    let candidate =
        settlement_candidate(rt, task, &carried, &anticipated, SettlementStage::PostMerge)
            .map_err(|reason| refusal::refused(id, &reason))?;

    let repo_root = rt.base().paths().repo_root.clone();
    let forge = rt.host().task_pr_forge();
    let mut fetched = Vec::new();
    match landed {
        Some(landed) => {
            if candidate
                .settlement_pr_numbers()
                .contains(&landed.pr_number)
                && let Some(merged) = forge.merged_pull_request(&repo_root, landed.pr_number)?
                && landed.matches_merged(&merged)
            {
                fetched.push(merged);
            }
        }
        None => {
            for number in candidate.settlement_pr_numbers() {
                fetched.extend(forge.merged_pull_request(&repo_root, number)?);
            }
        }
    }
    let Some(landing) = delivery_merge(rt, &candidate, &fetched, &OnceCell::new())? else {
        let refreshed_revoked = if candidate.revoked.is_some() {
            let claims = task::inspect_task_execution_claims(rt.stored(), id)?;
            candidate::revoked_handoff_with_claims(rt.stored(), &candidate.task, Some(&claims))
                .map_err(|reason| refusal::refused(id, &reason))?
        } else {
            None
        };
        let reason = match (
            refreshed_revoked.as_ref().or(candidate.revoked.as_ref()),
            candidate.backlog_delivery,
        ) {
            (Some(revoked), _) => candidate::revoked_handoff_unmerged(
                &rt.base().settings().pr_settings().conventions.branch_name,
                revoked,
                fetched.first(),
                id,
            ),
            (None, Some(BacklogDelivery::OwnerPublication(number))) => {
                format!("pull request #{number} has no merge matching its preserved publication")
            }
            (None, _) => match (landed, &candidate.manual_link) {
                (None, Some(linked)) => format!(
                    "its manually linked pull request #{} is not merged into {}",
                    linked.link.pull_request, linked.link.base_branch
                ),
                (Some(landed), _) => format!(
                    "landed pull request #{} (head {}, merge {}) does not match a qualifying delivery into {}",
                    landed.pr_number,
                    landed.head_sha,
                    landed.merge_commit,
                    delivery_target_branch(rt.stored(), &candidate.task)
                ),
                (None, None) => format!(
                    "none of its delivery pull requests is merged into its target branch {}",
                    delivery_target_branch(rt.stored(), &candidate.task)
                ),
            },
        };
        return Err(refusal::refused(id, &reason));
    };
    write_settlement_as(rt, &candidate, &landing, actor, pre_merge)
}

pub(super) fn backlog_delivery(rt: &Run, task: &Task) -> Result<BacklogDelivery, OrbitError> {
    // The indexed envelope is enough to skip owner runs without a recorded
    // PR. The preservation check hydrates only tasks with a matching record.
    if task.github_pr_number().is_some()
        && let Some(number) = TaskJob(rt).preserved_owner_settlement_pr(task)?
    {
        return Ok(BacklogDelivery::OwnerPublication(number));
    }
    if let Some(receipt) = task::handoff_receipt(rt, task)?
        && task::current_run_requeue_stands(task, &task::get_task_history(rt.stored(), &task.id)?)
        && task::get_task(rt.stored(), &task.id)?.spec_digest_matches(&receipt.task_spec_digest)
        && let Ok(number) = receipt.pull_request.parse()
    {
        return Ok(BacklogDelivery::FailureHandoff(number));
    }
    Err(OrbitError::InvalidInput(
        concat!(
            "there is no delivery pull request recorded for this backlog task. ",
            "`settle-merged` applies only when a delivery pull request merged outside Orbit",
        )
        .into(),
    ))
}

/// Tasks in `status` that external-merge settlement may consider.
///
/// Backlog is the whole drain population, and a backlog task settles only
/// when a requeue preserved its delivery. Listing it through the index
/// envelopes avoids a bundle read per backlog task on every admission
/// pass; the body is read later, and only when preservation evidence exists.
/// The other settleable statuses stay on the hydrated list: each is a
/// task a run is already touching, and settlement reads fields the
/// envelope does not carry.
fn settleable_tasks(rt: &Stored, status: TaskStatus) -> Result<Vec<Task>, OrbitError> {
    if status != TaskStatus::Backlog {
        return rt
            .stores()
            .tasks()
            .list_tasks_filtered(Some(status), None, None, None, None, None);
    }
    let filter = TaskListFilter {
        statuses: Some(vec![TaskStatus::Backlog]),
        ..TaskListFilter::default()
    };
    list_task_metadata_matching(rt.stores().tasks(), &filter)
}
