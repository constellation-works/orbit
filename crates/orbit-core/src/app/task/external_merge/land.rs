//! Land a task's delivery pull request through one call.
//!
//! The call merges the task's one open delivery PR at the head it has just
//! judged, then settles the task from that merge. The forge's branch protection
//! decides whether it merges: there is no bypass. Every condition that would
//! leave a merged PR unable to settle is checked before the merge, and a PR that
//! already merged settles without another request, so a retry after a lost reply
//! never merges twice. The required-check evidence the merge was judged on is
//! recorded on the task with the merged pull request, head and merge commit,
//! so a retry whose first settlement read failed still settles that merge with
//! its checks proven.

use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{ObservedEvidence, PostHandoffEvidence, UnmetCriteriaReport};
use serde::Serialize;
use std::time::{Duration, Instant};

use super::candidate::Candidate;
use super::candidate::{
    SettlementStage, delivers_candidate, landing_checks_required, recorded_pull_requests,
    settlement_authors, settlement_candidate,
};
use super::entry::settle_externally_merged_task_as;
use super::model::{HeadObservedEvidence, LandedPullRequest};
use crate::app::port::TaskJob;
use crate::app::port::TaskReview;
use crate::app::port::TaskWorkspaceAuto;
use crate::app::task;
use crate::app::task::{
    TaskPublicationPort, TaskRecordUpdateParams, TaskRecords, TaskReviewPort, TaskRunReadPort,
    TaskWorkspaceAutoPort,
};
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::task_pr_forge::HandoffLandingPullRequest;
use crate::runtime::task_pr_forge::{PullRequestBlockers, PullRequestMergeOutcome, TaskPrForge};

/// How long a landing waits while GitHub reports mergeability `UNKNOWN`.
///
/// A push to the base branch makes every open pull request `UNKNOWN` until
/// GitHub recomputes, often for 30–60 seconds on a busy integration branch.
/// Landing reads again after 5, 10, 20 and 40 seconds, then once more with
/// whatever of this budget remains, and then refuses with the same
/// `pull request #N mergeability is unknown` error. A reported conflict is
/// refused on the first read. The bound is fixed: the delay is GitHub's
/// recomputation, not an operator policy, so it is not a workspace setting.
const MERGEABILITY_UNKNOWN_BUDGET: Duration = Duration::from_secs(90);

/// Backoff before each further read, in seconds. The last read uses whatever
/// of [`MERGEABILITY_UNKNOWN_BUDGET`] remains after these steps.
const MERGEABILITY_UNKNOWN_BACKOFF_SECS: [u64; 4] = [5, 10, 20, 40];

/// The audit step a merge requested through `orbit.workflow.land` names.
pub(super) const LAND_TOOL_MERGE_STEP: &str = "workflow.land";

/// The stable code a refused landing's error starts with.
pub const TASK_LANDING_REFUSED: &str = "task_landing_refused";

/// A landed delivery pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskPullRequestLanding {
    /// The landed task.
    pub task_id: String,
    /// The merged pull request.
    pub pull_request: u64,
    /// The commit it merged as.
    pub merge_commit: String,
    /// The task's status after the call: `done`, or `review` when the merge
    /// has not settled yet.
    pub status: TaskStatus,
    /// Why the merged task did not settle in this call. The owner's next
    /// settlement pass completes it; merging again is neither needed nor possible.
    pub settlement_pending: Option<String>,
}

/// The open delivery pull requests a task has.
pub(super) enum OpenDelivery {
    /// None of the task's recorded pull requests is open.
    None,
    /// Exactly one open pull request delivers the task into its target branch.
    One { number: u64, target_branch: String },
    /// Several open pull requests deliver the task, ascending. Which one lands
    /// is not Orbit's choice.
    Several(Vec<u64>),
}

/// Outcome of checking a delivery pull request a second time and asking the
/// forge to merge it.
pub(super) enum DeliveryMergeOutcome {
    /// The forge merged the pull request, with the evidence observed on its head.
    Merged {
        head_sha: String,
        merge_commit: String,
        pre_merge: Vec<HeadObservedEvidence>,
    },
    /// Mergeability could not be read (`None` or `PullRequestMergeabilityUnknown`).
    BlockersUnavailable { reason: String },
    /// The pull request head moved from the judged `expected_head`.
    HeadChanged,
    /// The pull request conflicts with its base.
    Conflicting,
    /// Required checks are no longer ready (`failed`, `pending`, or absent
    /// passed checks when `require_passed_check` is set).
    ChecksNotReady {
        failed: Vec<String>,
        pending: Vec<String>,
    },
    /// The pull request no longer targets `expected_base`, or the base it was
    /// judged on moved its tip or required-check policy before the merge.
    TargetBranchChanged { reason: String },
    /// Required pre-landing review does not cover the pull request head
    /// (neither exact match nor conflict-free base refresh merges).
    ReviewNotSettled,
    /// No verified hosted pass covers an outstanding Bubblewrap criterion.
    CriteriaNotReady { reason: String },
    /// The forge refused the merge because the base branch moved concurrently;
    /// nothing merged and the next sweep may try again.
    BaseModified { reason: String },
    /// The forge itself refused the merge request.
    ForgeRefused { reason: String },
    /// A pre-send read or audit failed, so no merge request reached the forge.
    /// This is not a refusal: nothing was judged, and a later attempt may
    /// merge the same head.
    NotSent { reason: String },
}

impl DeliveryMergeOutcome {
    pub(super) fn into_merge(self, id: &str, number: u64) -> Result<LandedPullRequest, OrbitError> {
        match self {
            Self::Merged {
                head_sha,
                merge_commit,
                pre_merge,
            } => Ok(LandedPullRequest {
                pr_number: number,
                head_sha,
                merge_commit,
                pre_merge,
            }),
            Self::BlockersUnavailable { reason } | Self::TargetBranchChanged { reason } => {
                Err(landing_refused(id, reason))
            }
            Self::HeadChanged => Err(landing_refused(
                id,
                format_args!("pull request #{number} head changed since it was judged"),
            )),
            Self::Conflicting => Err(landing_refused(
                id,
                format_args!("pull request #{number} conflicts with its base"),
            )),
            Self::ChecksNotReady { failed, pending } => Err(landing_refused(
                id,
                format_args!(
                    "pull request #{number} has required checks failed {failed:?} and unfinished {pending:?}"
                ),
            )),
            Self::ReviewNotSettled => Err(landing_refused(
                id,
                format_args!(
                    "the required pre-landing review does not cover pull request #{number} head"
                ),
            )),
            Self::CriteriaNotReady { reason } => Err(landing_refused(id, reason)),
            Self::BaseModified { reason } | Self::ForgeRefused { reason } => Err(landing_refused(
                id,
                format_args!("the forge refused to merge pull request #{number}: {reason}"),
            )),
            // Not a landing refusal: the merge was never requested, so the
            // caller sees the underlying failure.
            Self::NotSent { reason } => Err(merge_not_sent(number, reason)),
        }
    }
}

enum KnownMergeBlockers {
    Ready(Box<PullRequestBlockers>),
    Unavailable(String),
}

pub(super) struct DeliveryMergePin<'a> {
    pub(super) head: Option<&'a str>,
    pub(super) head_branch: Option<&'a str>,
    pub(super) url: Option<&'a str>,
    pub(super) base: &'a str,
    pub(super) publication: Option<&'a task::NativePublicationIdentity>,
    pub(super) delivery_run: Option<&'a str>,
}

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
    let landing =
        super::waiting::land_waiting_delivery(rt, &task).map_err(|error| match error {
            OrbitError::InvalidInput(reason) => landing_refused(id, reason),
            error => error,
        })?;
    if let Some(landing) = landing {
        return Ok(landing);
    }
    let task = if super::interrupted::reconcile_completion_owner(rt, &task)? {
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
    if super::waiting::manual_merge_pending(rt, &candidate.task)? {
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
        &super::PullRequestMergeAttribution {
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
pub(super) fn anticipated_landing_evidence(history: &[TaskHistoryEntry]) -> Vec<ObservedEvidence> {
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
pub(super) fn open_delivery_pull_request(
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
pub(super) fn refuse_held_delivery(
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
        if let Some(hold) = super::interrupted::standing_hold(&task, &history) {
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

/// Merge at the checked head on the expected target. An owner may also
/// require a previously judged head or a complete required-check read.
pub(super) fn merge_delivery_pull_request(
    rt: &Run,
    id: &str,
    number: u64,
    pin: DeliveryMergePin<'_>,
    require_passed_check: bool,
    attribution: &super::PullRequestMergeAttribution<'_>,
    before_merge: impl FnOnce(&str) -> Result<(), OrbitError>,
) -> Result<DeliveryMergeOutcome, OrbitError> {
    let repo_root = rt.base().paths().repo_root.clone();
    let forge = rt.host().task_pr_forge();
    let virtual_wait = cfg!(all(debug_assertions, any(test, feature = "test-support")))
        && rt.base().environment().virtual_mergeability_wait;
    let blockers = match await_known_merge_blockers(number, forge, &repo_root, virtual_wait)? {
        KnownMergeBlockers::Ready(blockers) => *blockers,
        KnownMergeBlockers::Unavailable(reason) => {
            return Ok(DeliveryMergeOutcome::BlockersUnavailable { reason });
        }
    };
    if let Some(publication) = pin.publication
        && let Some(reason) = super::candidate::stopped_publication_mismatch(
            rt,
            publication,
            &blockers.pull,
            Some(pin.base),
            &blockers.head_sha,
        )
    {
        return Err(landing_refused(id, reason));
    }
    if pin.head.is_some_and(|head| head != blockers.head_sha)
        || pin
            .head_branch
            .is_some_and(|branch| branch != blockers.pull.head_branch)
    {
        return Ok(DeliveryMergeOutcome::HeadChanged);
    }
    if blockers.conflicting {
        return Ok(DeliveryMergeOutcome::Conflicting);
    }
    let task = task::get_task(rt.stored(), id)?;
    if !TaskReview(rt).handoff_landing_review_ready(&task, Some(&blockers.head_sha), None)? {
        return Ok(DeliveryMergeOutcome::ReviewNotSettled);
    }
    let refreshed_head =
        head_is_refreshed_past_reviewed_commit(rt.stored(), &task, &blockers.head_sha)?;
    let require_passed_check = require_passed_check || refreshed_head;
    if let Some(outcome) = check_required_checks_ready(number, &blockers, require_passed_check) {
        return Ok(outcome);
    }
    // [ORB-34907] Branch protection counts a skipped or neutral required
    // check as satisfied. A hosted job the review owed the pull request
    // must have run: until it reports an explicit success, landing waits.
    let owed = TaskReview(rt).landing_owed_hosted_checks(&task)?;
    let unproven = unproven_owed_checks(&owed, &blockers);
    if !unproven.is_empty() {
        return Ok(DeliveryMergeOutcome::ChecksNotReady {
            failed: Vec::new(),
            pending: unproven,
        });
    }
    let base = forge
        .lease_pull_request(&repo_root, &format!("#{number}"))?
        .filter(|bound| bound.number == number && !bound.merged)
        .map(|bound| bound.base_branch);
    if let Err(reason) = ensure_delivery_target_branch(number, base.as_deref(), pin.base) {
        return Ok(DeliveryMergeOutcome::TargetBranchChanged { reason });
    }
    if let Some(url) = pin.url
        && forge.open_pull_request_url(&repo_root, number)?.as_deref() != Some(url)
    {
        return Ok(DeliveryMergeOutcome::BlockersUnavailable {
            reason: format!(
                "open pull request #{number} does not match the repository of its publication"
            ),
        });
    }
    let bubblewrap = match bubblewrap_landing_evidence(rt.host(), id, number, &blockers) {
        Ok(evidence) => evidence,
        Err(OrbitError::PolicyDenied(reason)) => {
            return Ok(DeliveryMergeOutcome::CriteriaNotReady { reason });
        }
        Err(error) => return Err(error),
    };
    let message = orbit_engine::compose_squash_merge_message(
        rt.base().env(),
        &repo_root,
        std::slice::from_ref(&task),
        crate::runtime::pr_config(rt.base()),
        base.as_deref(),
        &blockers.head_sha,
        number,
    );
    // Immediately before the merge, and before `before_merge` records any
    // durable merge intent, the blockers and base this pull request was
    // judged on are reread. `before_merge` only checks and writes local state.
    // GitHub conditions the merge only on the head: a change in the seconds
    // between this read and the request is not detected.
    let fresh = match super::confirm_forge_merge_base(forge, &repo_root, number, &blockers) {
        Ok(fresh) => fresh,
        Err(reason) => return Ok(DeliveryMergeOutcome::TargetBranchChanged { reason }),
    };
    if fresh.head_sha != blockers.head_sha || fresh.pull.head_branch != blockers.pull.head_branch {
        return Ok(DeliveryMergeOutcome::HeadChanged);
    }
    if fresh.conflicting {
        return Ok(DeliveryMergeOutcome::Conflicting);
    }
    if let Some(outcome) = check_required_checks_ready(number, &fresh, require_passed_check) {
        return Ok(outcome);
    }
    let unproven = unproven_owed_checks(&owed, &fresh);
    if !unproven.is_empty() {
        return Ok(DeliveryMergeOutcome::ChecksNotReady {
            failed: Vec::new(),
            pending: unproven,
        });
    }
    if bubblewrap.is_some()
        && (fresh.requires_status_checks != Some(true) || fresh.passed_required_checks.is_empty())
    {
        return Ok(DeliveryMergeOutcome::CriteriaNotReady {
            reason: format!(
                "required checks and the deferred Bubblewrap tests must pass on pull request #{number} head {}",
                fresh.head_sha
            ),
        });
    }
    before_merge(&fresh.head_sha)?;
    // The last read before the send. A refusal here sent nothing, and the caller
    // settles whatever intent `before_merge` recorded.
    let delivery_run = pin.delivery_run.or(attribution.run_id);
    let clearance = super::clear_delivery_merge(rt, id, delivery_run)?;
    match super::audited_forge_merge(
        rt.stored(),
        forge,
        &repo_root,
        &super::PullRequestMerge {
            number,
            head_sha: &fresh.head_sha,
            message: &message,
        },
        clearance,
        attribution,
    )? {
        PullRequestMergeOutcome::Merged { merge_commit } => {
            let mut pre_merge: Vec<_> = required_checks_evidence(number, &fresh, &merge_commit)
                .into_iter()
                .collect();
            if let Some(evidence) = bubblewrap {
                pre_merge.push(HeadObservedEvidence::new(
                    number,
                    &fresh.head_sha,
                    Some(merge_commit.clone()),
                    evidence,
                ));
            }
            for evidence in &pre_merge {
                record_pre_merge_evidence(rt.stored(), id, evidence);
            }
            Ok(DeliveryMergeOutcome::Merged {
                head_sha: fresh.head_sha,
                merge_commit,
                pre_merge,
            })
        }
        PullRequestMergeOutcome::BaseModified { reason } => {
            Ok(DeliveryMergeOutcome::BaseModified { reason })
        }
        PullRequestMergeOutcome::Refused { reason } => {
            Ok(DeliveryMergeOutcome::ForgeRefused { reason })
        }
        PullRequestMergeOutcome::NotSent { reason } => Ok(DeliveryMergeOutcome::NotSent { reason }),
    }
}

pub(super) fn bubblewrap_landing_evidence(
    rt: &Host,
    id: &str,
    number: u64,
    blockers: &PullRequestBlockers,
) -> Result<Option<ObservedEvidence>, OrbitError> {
    let history = task::get_task_history(rt.stored(), id)?;
    let report = match UnmetCriteriaReport::current_unmet(&history) {
        Ok(Some(report))
            if report
                .owed_kinds()
                .contains(&PostHandoffEvidence::BubblewrapTests) =>
        {
            report
        }
        Ok(_) => return Ok(None),
        Err(reason) => return Err(OrbitError::PolicyDenied(reason)),
    };
    let head = &blockers.head_sha;
    let pending = || {
        format!(
            "required checks and the deferred Bubblewrap tests must pass on pull request #{number} head {head}"
        )
    };
    if blockers.requires_status_checks != Some(true)
        || blockers.passed_required_checks.is_empty()
        || !blockers.unreported_required_checks.is_empty()
        || !blockers.inconclusive_required_checks.is_empty()
    {
        return Err(OrbitError::PolicyDenied(pending()));
    }
    let observed = match rt.task_pr_forge().hosted_bubblewrap_tests(
        &rt.base().paths().repo_root,
        number,
        head,
        false,
    ) {
        Ok(Some(observed)) => observed,
        Ok(None) => return Err(OrbitError::PolicyDenied(pending())),
        Err(error) => return Err(OrbitError::PolicyDenied(format!("{}: {error}", pending()))),
    };
    let mut observed = [
        observed,
        landing_checks_required(),
        ObservedEvidence::new(PostHandoffEvidence::Merged, ""),
    ];
    let settlement = report.settle_with(&observed);
    if let Some(hold) = settlement.hold {
        return Err(OrbitError::PolicyDenied(format!("{}: {hold}", pending())));
    }
    // Retain only evidence this task needed, rather than the complete CI inventory.
    observed[0].bubblewrap_tests.retain(|test| {
        report
            .criteria
            .iter()
            .any(|criterion| criterion.bubblewrap_tests.contains(test))
    });
    let [bubblewrap, ..] = observed;
    Ok(Some(bubblewrap))
}

/// Check whether `blockers` satisfies every required-check gate for merging
/// pull request `number`.
fn check_required_checks_ready(
    number: u64,
    blockers: &PullRequestBlockers,
    require_passed_check: bool,
) -> Option<DeliveryMergeOutcome> {
    if !blockers.failed_required_checks.is_empty() || !blockers.pending_required_checks.is_empty() {
        return Some(DeliveryMergeOutcome::ChecksNotReady {
            failed: blockers.failed_required_checks.clone(),
            pending: blockers.pending_required_checks.clone(),
        });
    }
    if let Some(detail) = incomplete_required_checks_reason(blockers) {
        return Some(DeliveryMergeOutcome::CriteriaNotReady {
            reason: format!(
                "complete required-check proof is unavailable for pull request #{number} head {}: {detail}",
                blockers.head_sha
            ),
        });
    }
    if require_passed_check && blockers.passed_required_checks.is_empty() {
        return Some(DeliveryMergeOutcome::ChecksNotReady {
            failed: blockers.failed_required_checks.clone(),
            pending: blockers.pending_required_checks.clone(),
        });
    }
    None
}

/// Why `blockers` does not prove every required check from the base's rulesets
/// and classic branch protection passed explicitly on the head. Returns `None`
/// when the policy is readable and every required check passed explicitly
/// (including an empty policy with zero checks on the head).
pub(crate) fn incomplete_required_checks_reason(blockers: &PullRequestBlockers) -> Option<String> {
    if blockers.requires_status_checks.is_none() {
        return Some(match &blockers.policy_read_failure {
            Some(why) => format!("required-check policy could not be read ({why})"),
            None => "required-check policy is unreadable".to_string(),
        });
    }
    if !blockers.unreported_required_checks.is_empty() {
        return Some(format!(
            "required checks have not reported yet: {:?}",
            blockers.unreported_required_checks
        ));
    }
    if !blockers.inconclusive_required_checks.is_empty() {
        return Some(format!(
            "required checks are inconclusive (skipped or neutral): {:?}",
            blockers.inconclusive_required_checks
        ));
    }
    if blockers.requires_status_checks == Some(true) && blockers.passed_required_checks.is_empty() {
        return Some("no required check has passed on the head".to_string());
    }
    None
}

/// The checks in `owed` that have no explicit success among the required
/// checks on the head: not reported as passed, or only skipped or neutral.
/// Names compare ignoring case and surrounding space.
pub(super) fn unproven_owed_checks(owed: &[String], blockers: &PullRequestBlockers) -> Vec<String> {
    let same = |left: &str, right: &str| left.trim().eq_ignore_ascii_case(right.trim());
    owed.iter()
        .filter(|name| {
            !blockers
                .passed_required_checks
                .iter()
                .any(|passed| same(passed, name))
                || blockers
                    .inconclusive_required_checks
                    .iter()
                    .any(|inconclusive| same(inconclusive, name))
        })
        .cloned()
        .collect()
}

/// Every required check passed on the head about to merge: at least one
/// passed, and none failed, is pending, went unreported or is inconclusive. A
/// skipped or neutral check is inconclusive, so it withholds this evidence
/// even when the merge itself succeeds. `None` otherwise, so a criterion owed
/// to the required checks keeps holding. Other completion routes apply their
/// own documented rules.
pub(super) fn required_checks_evidence(
    number: u64,
    blockers: &PullRequestBlockers,
    merge_commit: &str,
) -> Option<HeadObservedEvidence> {
    (blockers.failed_required_checks.is_empty()
        && blockers.pending_required_checks.is_empty()
        && blockers.unreported_required_checks.is_empty()
        && blockers.inconclusive_required_checks.is_empty()
        && !blockers.passed_required_checks.is_empty())
    .then(|| {
        HeadObservedEvidence::new(
            number,
            blockers.head_sha.clone(),
            Some(merge_commit.to_string()),
            ObservedEvidence::new(
                PostHandoffEvidence::RequiredChecks,
                format!(
                    "pull request #{number} required checks passed on head {}: {}",
                    blockers.head_sha,
                    blockers.passed_required_checks.join(", ")
                ),
            ),
        )
    })
}

/// Record on task `id` the required-check evidence of the merge Orbit just
/// made, so a settlement that cannot verify that merge in this call (a failed
/// post-merge read, a lost process) still proves its checks when it retries.
/// The merge has already happened, so a failed write is logged, not returned:
/// this call's settlement still carries the evidence, and a later one holds.
fn record_pre_merge_evidence(rt: &Stored, id: &str, evidence: &HeadObservedEvidence) {
    let entry = evidence.history_entry(chrono::Utc::now(), task::SYSTEM_ACTOR_LABEL);
    if let Err(error) = rt.stores().task_records().update(
        id,
        TaskRecordUpdateParams {
            actor: task::SYSTEM_ACTOR_LABEL.to_string(),
            append_history: vec![entry],
            ..TaskRecordUpdateParams::default()
        },
    ) {
        tracing::warn!(
            target: "orbit.core.external_merge",
            task_id = id,
            error = %error,
            "merged a delivery pull request but could not record its required-check evidence"
        );
    }
}

/// Whether `task` has a recorded review certificate whose reviewed commit
/// differs from `head_sha` (meaning `head_sha` is a refreshed head on
/// which required checks must explicitly pass before landing).
fn head_is_refreshed_past_reviewed_commit(
    rt: &Stored,
    task: &Task,
    head_sha: &str,
) -> Result<bool, OrbitError> {
    use orbit_types::workflow::{REVIEW_GATE_ARTIFACT, ReviewCertificate};
    let Some(artifact) = task::get_task_artifact(rt, &task.id, REVIEW_GATE_ARTIFACT)? else {
        return Ok(false);
    };
    let Ok(certificate) = serde_json::from_slice::<ReviewCertificate>(&artifact.content) else {
        return Ok(false);
    };
    Ok(certificate.final_candidate.commit != head_sha)
}

/// The failure of a merge that was never requested. It is not a landing
/// refusal, so callers treat it as an ordinary retryable error.
pub(super) fn merge_not_sent(number: u64, reason: impl std::fmt::Display) -> OrbitError {
    OrbitError::Execution(format!(
        "pull request #{number} was not merged; no merge request was sent: {reason}"
    ))
}

pub(super) fn landing_refused(id: &str, reason: impl std::fmt::Display) -> OrbitError {
    OrbitError::PolicyDenied(format!(
        "{TASK_LANDING_REFUSED}: task '{id}' did not land: {reason}"
    ))
}

/// Refuse landing when `observed_base` does not match the `expected_base`
/// established during candidate selection.
pub(super) fn ensure_delivery_target_branch(
    number: u64,
    observed_base: Option<&str>,
    expected_base: &str,
) -> Result<(), String> {
    if observed_base == Some(expected_base) {
        return Ok(());
    }
    Err(format!(
        "pull request #{number} targets {}, not its delivery target branch {expected_base}",
        observed_base.unwrap_or("no branch")
    ))
}

/// Read what holds `number` back, waiting out GitHub's `UNKNOWN` mergeability
/// window. A conflict, a closed pull request and any other forge error return
/// on the first read.
fn await_known_merge_blockers(
    number: u64,
    forge: &dyn TaskPrForge,
    repo_root: &std::path::Path,
    virtual_wait: bool,
) -> Result<KnownMergeBlockers, OrbitError> {
    let started = Instant::now();
    let mut virtual_elapsed = virtual_wait.then_some(Duration::ZERO);
    let mut attempt = 0_u32;
    loop {
        match forge.pull_request_blockers(repo_root, number) {
            Ok(Some(blockers)) => return Ok(KnownMergeBlockers::Ready(Box::new(blockers))),
            Ok(None) => {
                return Ok(KnownMergeBlockers::Unavailable(format!(
                    "the forge cannot say what holds pull request #{number} back"
                )));
            }
            Err(OrbitError::PullRequestMergeabilityUnknown { .. }) => {
                let elapsed = virtual_elapsed.unwrap_or_else(|| started.elapsed());
                let remaining = MERGEABILITY_UNKNOWN_BUDGET.saturating_sub(elapsed);
                // One more step than the documented backoff, so a clock that
                // does not advance cannot spin.
                if remaining.is_zero() || attempt > MERGEABILITY_UNKNOWN_BACKOFF_SECS.len() as u32 {
                    return Ok(KnownMergeBlockers::Unavailable(
                        OrbitError::PullRequestMergeabilityUnknown { number }.to_string(),
                    ));
                }
                let delay = mergeability_backoff(attempt, remaining);
                attempt = attempt.saturating_add(1);
                if delay.is_zero() {
                    return Ok(KnownMergeBlockers::Unavailable(
                        OrbitError::PullRequestMergeabilityUnknown { number }.to_string(),
                    ));
                }
                tracing::debug!(
                    target: "orbit.core.external_merge",
                    pull_request = number,
                    wait_secs = delay.as_secs(),
                    "landing waits while GitHub computes mergeability"
                );
                if let Some(elapsed) = virtual_elapsed.as_mut() {
                    *elapsed = elapsed.saturating_add(delay);
                } else {
                    std::thread::sleep(delay);
                }
            }
            Err(error) => return Err(error),
        }
    }
}

fn mergeability_backoff(attempt: u32, remaining: Duration) -> Duration {
    let step = MERGEABILITY_UNKNOWN_BACKOFF_SECS
        .get(usize::try_from(attempt).unwrap_or(usize::MAX))
        .copied()
        .unwrap_or(40);
    Duration::from_secs(step).min(remaining)
}
