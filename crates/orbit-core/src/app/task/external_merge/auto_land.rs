//! The owner's follow-through for a delivered pull request nobody is left to
//! merge [ORB-25966].
//!
//! A delivery run that was authorised to complete (`completion: done`) can
//! end with its pull request open and the task in `review`: the run held
//! after a checks retrigger or a rerun hold, or its watch ended before the
//! checks went green. Nothing watched the pull request after that, so an
//! operator merged it by hand. Each owner sweep pass now finishes it: the same
//! merge and settlement as `orbit.workflow.land`, for a task that meets all of
//! these:
//!
//! - it is in `review`, no run or claim of its own is live, and no decision
//!   request is open;
//! - its newest delivery run carried `completion: done` and ended `success`
//!   or `held` on a delivery hold a fresh forge read can clear;
//! - the task carries no hold, no `completion.hold` rule holds it (unless an
//!   operator approved that exact hold from the dashboard and no other rule
//!   matches), and the pre-landing review covers the pull request's head;
//! - its one open delivery pull request (several record
//!   `ambiguous_delivery_pull_requests` and merge nothing) is mergeable with
//!   every required check passed (after a held run, at least one required
//!   check must have passed on the head: a read that reports none is not
//!   evidence, so a held run never merges before its checks ran
//!   [ORB-26389]), and, when a stopped native run published it, still is the
//!   revision that run published: settlement rejects any other, so a moved
//!   branch records `publication_identity_changed` and merges nothing.
//!
//! The owner sweep runs this phase for each owner workspace it reaches while
//! the per-tick deadline remains. An invocation that finds the host sweep lock
//! busy exits without running phases. A workspace reached after the deadline
//! is skipped for that tick. A later tick retries a skipped workspace only if
//! it acquires the lock and reaches the workspace before its own deadline;
//! checks still running or mergeability GitHub has not computed are also
//! checked again when a later tick reaches the workspace.
//! Successive ticks can skip the same workspace, so there is no elapsed-time
//! upper bound for a skipped workspace.
//!
//! Each merge writes `pr_merge` audit rows naming the delivery run it acts on
//! and the `owner_sweep.auto_land` step (see `merge_audit`).
//!
//! A task that cannot be merged does not sit silently: the pass appends one
//! [`LANDING_FOLLOW_UP_EVENT`] entry naming a typed `code`, the `owner` of the
//! next step and the pull request head, once per code and head. A review task
//! whose last observed checks passed but whose delivery never carried
//! completion authority (a run that had it and stopped is not that case)
//! records `completion_not_authorized` with the operator as owner: merging it
//! is the operator's choice, never Orbit's.
//!
//! Any other stop that still stands thirty minutes after the pass first
//! recorded it on the same pull request and head raises one decision request
//! on a human-crew holder task, and each pass archives a holder whose stop has
//! ended ([`super::landing_stop`]).

use orbit_common::OrbitError;
use orbit_types::task::{
    DecisionRequestState, Task, TaskHistoryEntry, TaskStatus, decision_requests_from_history,
};
use orbit_types::workflow::handoff::{
    HistoricalLandingChecksObservation, LandingChecksObservationState,
};
use orbit_types::workflow::{COMPLETION_HELD_EVENT, DeliveryRefusal, current_completion_hold};
use serde::{Deserialize, Serialize};

use super::candidate::{settlement_candidate, stopped_publication_mismatch};
use super::entry::settle_externally_merged_task_as;
use super::land::{DeliveryMergeOutcome, DeliveryMergePin, OpenDelivery, merge_not_sent};
use super::land::{merge_delivery_pull_request, open_delivery_pull_request};
use super::landing_stop::{StoppedDelivery, ask_when_stood, close_ended_holders};
use super::merge_audit::delivery_run_out_of_reach;
use super::model::LandedPullRequest;
use super::refusal_log::{KIND_LAND, PASS_LAND, PassNotices};
use crate::app::port::TaskJob;
use crate::app::port::TaskReview;
use crate::app::port::TaskWorkspaceAuto;
use crate::app::task;
use crate::app::task::{
    DeliveryCompletion, TaskPublicationPort, TaskRecordUpdateParams, TaskRecords, TaskReviewPort,
    TaskRunReadPort, TaskWorkspaceAutoPort,
};
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::run_input::carried_task_ids;

/// History event recorded when the owner leaves a review task's pull request
/// unmerged and names why and who acts next. The note is a
/// [`LandingFollowUp`].
pub const LANDING_FOLLOW_UP_EVENT: &str = "landing_follow_up";

/// Who records the follow-up and settles the merge in task history, and the
/// filer a landing stop's decision request is raised as.
pub(super) const AUTO_LAND_ACTOR: &str = "owner-landing";

/// The audit step an owner sweep's automatic landing names. Its row's run is
/// the completion-authorised delivery run the merge acts on.
const AUTO_LAND_MERGE_STEP: &str = "owner_sweep.auto_land";

/// Follow-up code for a task with several open delivery pull requests.
pub(super) const AMBIGUOUS_DELIVERY_CODE: &str = "ambiguous_delivery_pull_requests";

/// Follow-up code for passed checks on a delivery that never carried
/// completion authority: the merge is the operator's, so it never asks.
pub(super) const COMPLETION_NOT_AUTHORIZED_CODE: &str = "completion_not_authorized";

/// The owner of a follow-up that needs a person.
pub const FOLLOW_UP_OWNER_OPERATOR: &str = "operator";

/// Why the owner left a review task's pull request unmerged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandingFollowUp {
    /// Stable reason code: `completion_not_authorized`,
    /// `pull_request_conflicting`, `required_checks_failed`,
    /// `publication_identity_changed`, `review_not_settled`, `merge_refused` or
    /// `ambiguous_delivery_pull_requests`.
    pub code: String,
    /// Who acts next: `operator`.
    pub owner: String,
    /// The pull request; for `ambiguous_delivery_pull_requests`, the lowest of
    /// the several open ones (the detail lists all).
    pub pull_request: u64,
    /// The pull request head the reason was judged at.
    pub head_sha: Option<String>,
    /// One line with the specifics.
    pub detail: String,
}

/// A pull request the owner merged and settled on its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoLanding {
    /// The settled task.
    pub task_id: String,
    /// The merged pull request.
    pub pull_request: u64,
    /// The commit it merged as.
    pub merge_commit: String,
}

/// Merge and settle every `review` task whose authorised delivery left a
/// mergeable pull request behind (the owner pass; see the module docs). A
/// task that cannot be judged or written is logged and skipped.
pub fn land_completion_authorized_tasks(rt: &Run) -> Result<Vec<AutoLanding>, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    let tasks = rt.stored().stores().tasks().list_tasks_filtered(
        Some(TaskStatus::Review),
        None,
        None,
        None,
        None,
        None,
    )?;
    let mut landed = Vec::new();
    let mut notices = PassNotices::open(&rt.base().paths().state_dir, PASS_LAND);
    let carried = if tasks.is_empty() {
        Default::default()
    } else {
        TaskWorkspaceAuto(rt.stored()).live_leaf_task_ids()?
    };
    for task in tasks {
        let id = task.id.clone();
        match auto_land_one(rt, task, &carried) {
            Ok(Some(landing)) => landed.push(landing),
            Ok(None) => {}
            // Another task of the delivery is held, or the hold is seconds
            // old. A later pass asks again.
            Err(OrbitError::DeliveryRefused {
                refusal: DeliveryRefusal::TaskHeld,
                ..
            }) => {}
            Err(error) => {
                if notices.admit(KIND_LAND, &id, &error.to_string()) {
                    tracing::warn!(
                        target: "orbit.core.external_merge",
                        task_id = %id,
                        error = %error,
                        "could not land a task's delivered pull request"
                    );
                }
            }
        }
    }
    notices.complete();
    // After the landings, so a pull request merged on this pass closes its
    // holder on this pass too.
    close_ended_holders(rt)?;
    Ok(landed)
}

fn auto_land_one(
    rt: &Run,
    task: Task,
    carried: &std::collections::BTreeSet<String>,
) -> Result<Option<AutoLanding>, OrbitError> {
    let id = task.id.clone();
    let history = task::get_task_history(rt.stored(), &id)?;
    if decision_requests_from_history(&task, &history, None, chrono::Utc::now())
        .iter()
        .any(|request| request.state == DecisionRequestState::Open)
    {
        return Ok(None);
    }
    let (run_id, needs_passed_check, claimed) = match TaskJob(rt).delivery_completion(&id)? {
        DeliveryCompletion::Live => return Ok(None),
        DeliveryCompletion::NotAuthorized => {
            record_unauthorized_follow_up(rt.stored(), &task, &history)?;
            return Ok(None);
        }
        // The run had completion authority and stopped; its own hold or
        // failure carries the disposition, not a missing-authority note.
        DeliveryCompletion::Stopped => return Ok(None),
        DeliveryCompletion::RuleHeld(run_id) => {
            if current_completion_hold(task.status, &history).is_none_or(|h| h.run_id != run_id) {
                return Ok(None);
            }
            (run_id, true, false)
        }
        DeliveryCompletion::Authorized {
            run_id,
            needs_passed_check,
            claimed,
        } => (run_id, needs_passed_check, claimed),
    };
    let approval = if current_completion_hold(task.status, &history).is_some() {
        let Ok(Some(approval)) = super::owner_approval::pending(rt, &task, &history) else {
            return Ok(None);
        };
        Some(approval)
    } else {
        None
    };
    if task.hold.is_some() || super::waiting::manual_merge_pending(rt, &task)? {
        return Ok(None);
    }
    let delivery = StoppedDelivery {
        run_id: &run_id,
        held: needs_passed_check,
        claimed,
    };
    // Record the stop, then ask the operator once it has stood (see
    // `super::landing_stop`). `pulls` are the pull requests the stop names:
    // the one judged, or every open one for an ambiguity. A failed ask is
    // logged: the follow-up stays recorded and the next pass judges again.
    let stop = |follow_up: LandingFollowUp, pulls: &[u64]| -> Result<(), OrbitError> {
        record_follow_up(rt.stored(), &task, &history, follow_up.clone())?;
        if let Err(error) = ask_when_stood(rt, &task, &history, &follow_up, pulls, &delivery) {
            tracing::warn!(
                target: "orbit.core.external_merge",
                task_id = %task.id,
                code = %follow_up.code,
                error = %error,
                "could not raise the landing stop's decision request"
            );
        }
        Ok(())
    };
    // A partial owed to the required checks or the merge does not stop the
    // landing: the merge below checks both before it settles.
    let anticipated = super::land::anticipated_landing_evidence(&history);
    let Ok(candidate) = settlement_candidate(
        rt,
        task.clone(),
        carried,
        &anticipated,
        super::candidate::SettlementStage::PreMerge,
    ) else {
        return Ok(None);
    };
    if candidate.revoked.is_some()
        || task::ensure_mutation_proposals_applied(rt.stored(), &candidate.task).is_err()
    {
        return Ok(None);
    }
    let (number, expected_base) = match open_delivery_pull_request(rt.host(), &candidate)? {
        OpenDelivery::One {
            number,
            target_branch,
        } => (number, target_branch),
        OpenDelivery::None => return Ok(None),
        OpenDelivery::Several(numbers) => {
            // Choosing between them is the operator's: merge nothing and
            // say so on the task.
            stop(
                LandingFollowUp {
                    code: AMBIGUOUS_DELIVERY_CODE.to_string(),
                    owner: FOLLOW_UP_OWNER_OPERATOR.to_string(),
                    pull_request: numbers[0],
                    head_sha: None,
                    detail: format!(
                        "several open pull requests deliver this task: {numbers:?}; \
                         close all but the one to land"
                    ),
                },
                &numbers,
            )?;
            return Ok(None);
        }
    };
    let repo_root = rt.base().paths().repo_root.clone();
    let forge = rt.host().task_pr_forge();
    let blockers = match forge.pull_request_blockers(&repo_root, number) {
        Ok(Some(blockers)) => blockers,
        // GitHub is still computing mergeability, or cannot say: the next
        // pass reads again.
        Ok(None) | Err(OrbitError::PullRequestMergeabilityUnknown { .. }) => {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let head = blockers.head_sha.clone();
    let follow_up = |code: &str, detail: String| LandingFollowUp {
        code: code.to_string(),
        owner: FOLLOW_UP_OWNER_OPERATOR.to_string(),
        pull_request: number,
        head_sha: Some(head.clone()),
        detail,
    };
    let base = forge
        .lease_pull_request(&repo_root, &format!("#{number}"))?
        .map(|bound| bound.base_branch);
    // A stopped native run's publication is the revision settlement will
    // accept after the merge; a pull request that moved off it would merge
    // the wrong revision and leave the task in review.
    let publication = if approval.is_some() {
        TaskJob(rt).stopped_publication_for_settlement(&candidate.task)?
    } else {
        TaskJob(rt).stopped_publication_identity(&candidate.task)?
    };
    let successor = publication
        .as_ref()
        .filter(|proof| proof.replaced_head.is_some());
    if let Some(proof) = &publication
        && let Some(difference) =
            stopped_publication_mismatch(rt, proof, &blockers.pull, base.as_deref(), &head)
    {
        stop(
            follow_up(
                "publication_identity_changed",
                format!(
                    "pull request #{number} no longer matches the publication its run \
                     recorded: {difference}"
                ),
            ),
            &[number],
        )?;
        return Ok(None);
    }
    if let Err(reason) =
        super::land::ensure_delivery_target_branch(number, base.as_deref(), &expected_base)
    {
        stop(follow_up("merge_refused", reason), &[number])?;
        return Ok(None);
    }
    if blockers.conflicting {
        stop(
            follow_up(
                "pull_request_conflicting",
                format!("pull request #{number} conflicts with its base"),
            ),
            &[number],
        )?;
        return Ok(None);
    }
    if !blockers.failed_required_checks.is_empty() {
        stop(
            follow_up(
                "required_checks_failed",
                format!(
                    "required checks failed on pull request #{number}: {:?}",
                    blockers.failed_required_checks
                ),
            ),
            &[number],
        )?;
        return Ok(None);
    }
    if !blockers.pending_required_checks.is_empty()
        || super::land::incomplete_required_checks_reason(&blockers).is_some()
    {
        return Ok(None);
    }
    // A held run has no check evidence until a required check passes on
    // the head; a forge read with none is not permission to merge
    // [ORB-26389]. The next pass reads again.
    if needs_passed_check && blockers.passed_required_checks.is_empty() {
        return Ok(None);
    }
    if !TaskReview(rt).handoff_landing_review_ready(&task, Some(&head), None)? {
        stop(
            follow_up(
                "review_not_settled",
                "the required pre-landing review does not cover the pull request head".to_string(),
            ),
            &[number],
        )?;
        return Ok(None);
    }
    if approval.is_none()
        && let Some(base) = base.as_deref()
        && let Some(hold) = orbit_engine::candidate_completion_hold(
            rt.base().env(),
            rt.base().completion_hold_rules(),
            &task,
            &repo_root,
            base,
            &head,
            &run_id,
        )?
    {
        // The same record a held run leaves: the task now carries its
        // reason and an operator approves it after merging by hand.
        rt.stored().stores().task_records().update(
            &id,
            TaskRecordUpdateParams {
                actor: AUTO_LAND_ACTOR.to_string(),
                append_history: vec![
                    TaskHistoryEntry::new(
                        chrono::Utc::now(),
                        AUTO_LAND_ACTOR,
                        COMPLETION_HELD_EVENT,
                    )
                    .with_note(Some(hold.summary()))
                    .with_decision(Some(orbit_types::task::TaskDecision::CompletionHeld(hold))),
                ],
                expected_status: Some(vec![TaskStatus::Review]),
                ..Default::default()
            },
        )?;
        return Ok(None);
    }
    // The run that published the pull request, whose tasks the merge clears.
    let delivery_run = publication
        .as_ref()
        .map_or(run_id.as_str(), |proof| proof.publisher.as_str());
    let mut intent = None;
    let approved = approval.as_ref().map(|a| &a.version);
    let outcome = merge_delivery_pull_request(
        rt,
        &id,
        number,
        DeliveryMergePin {
            head: Some(&head),
            head_branch: approved
                .map(|v| v.branch.as_str())
                .or_else(|| publication.as_ref().map(|p| p.branch.as_str())),
            url: approved
                .map(|v| v.url.as_str())
                .or_else(|| publication.as_ref().and_then(|p| p.url.as_deref())),
            base: &expected_base,
            publication: None,
            delivery_run: Some(delivery_run),
        },
        needs_passed_check || successor.is_some(),
        &super::PullRequestMergeAttribution {
            run_id: Some(&run_id),
            step: AUTO_LAND_MERGE_STEP,
            task_id: Some(&id),
        },
        // The checks above asked for this task; a run may have carried more.
        |head| match &approval {
            Some(a) => {
                // The approval already says why this delivery cannot be
                // cleared: send nothing and add nothing to the task.
                if let Err(refusal) = super::clear_delivery_merge(rt, &id, Some(delivery_run))
                    && a.says_not_sent(&task_held_not_sent(rt, &id, delivery_run, number, &refusal))
                {
                    return Err(refusal);
                }
                intent = Some(a.reserve(rt, &task, number, &expected_base, head)?);
                Ok(())
            }
            None => super::land::refuse_held_delivery(rt, &id, &expected_base, head, None),
        },
    );
    if let (Some(a), Some(intent)) = (&approval, intent) {
        match &outcome {
            Ok(DeliveryMergeOutcome::BaseModified { reason }) => {
                a.not_sent(
                    rt,
                    intent,
                    &format!(
                        "The base branch was modified before the merge ({reason}). Orbit will try again."
                    ),
                )?;
            }
            Ok(DeliveryMergeOutcome::ForgeRefused { reason }) => {
                a.refused(rt, intent, reason)?;
            }
            Ok(DeliveryMergeOutcome::NotSent { reason }) => {
                a.not_sent(
                    rt,
                    intent,
                    &format!("The merge was not sent ({reason}). Orbit will try again."),
                )?;
            }
            Err(
                refusal @ OrbitError::DeliveryRefused {
                    refusal: DeliveryRefusal::TaskHeld,
                    ..
                },
            ) => {
                a.not_sent(
                    rt,
                    intent,
                    &task_held_not_sent(rt, &id, delivery_run, number, refusal),
                )?;
            }
            Err(error)
                if error.private_vcs_failure().is_some_and(|failure| {
                    failure.class == orbit_common::PrivateVcsFailureClass::LocalMergeQuotaRefused
                }) =>
            {
                a.not_sent(
                    rt,
                    intent,
                    &format!(
                        "The merge was not sent because GitHub quota was exhausted ({error}). Orbit will try again."
                    ),
                )?;
            }
            // Any other error may have reached the forge: keep the intent open
            // until the merge outcome is confirmed.
            _ => {}
        }
    }
    let outcome = outcome?;
    match outcome {
        DeliveryMergeOutcome::Merged {
            head_sha,
            merge_commit,
            pre_merge,
        } => {
            let landed = LandedPullRequest {
                pr_number: number,
                head_sha,
                merge_commit: merge_commit.clone(),
                pre_merge,
            };
            // The work has landed; a settlement that fails here is read
            // again from the merge by the next settlement pass.
            if let Err(error) =
                settle_externally_merged_task_as(rt, &id, Some(AUTO_LAND_ACTOR), Some(&landed))
            {
                tracing::warn!(
                    target: "orbit.core.external_merge",
                    task_id = %id,
                    error = %error,
                    "merged a delivered pull request but could not settle its task yet"
                );
            }
            Ok(Some(AutoLanding {
                task_id: id,
                pull_request: number,
                merge_commit,
            }))
        }
        // The head moved, checks restarted, or mergeability became
        // unavailable before the merge request: wait so the next pass
        // judges the current state instead of instructing manual merge.
        DeliveryMergeOutcome::BlockersUnavailable { .. } | DeliveryMergeOutcome::HeadChanged => {
            Ok(None)
        }
        DeliveryMergeOutcome::CriteriaNotReady { .. } => Ok(None),
        DeliveryMergeOutcome::Conflicting => {
            stop(
                follow_up(
                    "pull_request_conflicting",
                    format!("pull request #{number} conflicts with its base"),
                ),
                &[number],
            )?;
            Ok(None)
        }
        DeliveryMergeOutcome::ChecksNotReady { failed, .. } => {
            if !failed.is_empty() {
                stop(
                    follow_up(
                        "required_checks_failed",
                        format!("required checks failed on pull request #{number}: {failed:?}"),
                    ),
                    &[number],
                )?;
            }
            Ok(None)
        }
        DeliveryMergeOutcome::TargetBranchChanged { reason } => {
            stop(follow_up("merge_refused", reason), &[number])?;
            Ok(None)
        }
        DeliveryMergeOutcome::ReviewNotSettled => {
            stop(
                follow_up(
                    "review_not_settled",
                    "the required pre-landing review does not cover the pull request head"
                        .to_string(),
                ),
                &[number],
            )?;
            Ok(None)
        }
        // Base moved concurrently during the merge request; GitHub merged
        // nothing, so the next pass tries again.
        DeliveryMergeOutcome::BaseModified { .. } => Ok(None),
        // No merge request was sent: no stop or decision, so the failure
        // reaches the sweep warning and a later pass retries the same head.
        DeliveryMergeOutcome::NotSent { reason } => Err(merge_not_sent(number, reason)),
        DeliveryMergeOutcome::ForgeRefused { reason } => {
            stop(
                follow_up(
                    "merge_refused",
                    format!("the forge refused to merge pull request #{number}: {reason}"),
                ),
                &[number],
            )?;
            Ok(None)
        }
    }
}

/// What an unsent approval says of a `delivery_task_held` refusal. The same
/// refusal answers for a delivery that cannot be read, where no hold is there
/// to release, and for a run this host cannot read, where only a merge by hand
/// moves the task.
fn task_held_not_sent(
    rt: &Run,
    id: &str,
    run_id: &str,
    number: u64,
    refusal: &OrbitError,
) -> String {
    let out_of_reach = task::get_task(rt.stored(), id)
        .and_then(|task| delivery_run_out_of_reach(rt, &task, run_id));
    let by_hand = format!(
        "Check that no task in the pull request has a hold, merge pull request #{number} on \
         GitHub, then run `orbit task settle-merged <task-id>` for each task."
    );
    // A run that cannot be read now says nothing new: the refusal does.
    if let Ok(Some(cause)) = out_of_reach {
        return format!("The merge was not sent because {cause} ({run_id}). {by_hand}");
    }
    match orbit_engine::unread_merge_refusal(refusal) {
        Some(unread) => {
            if let Some(members) = malformed_recorded_members(rt, run_id) {
                format!(
                    "The merge was not sent because the delivery records a task id that is not a \
                     task ({members}). Correct the recorded membership. To land pull request \
                     #{number} on GitHub instead, merge it and run `orbit task settle-merged \
                     <task-id>` for each real task."
                )
            } else {
                format!(
                    "The merge was not sent because {unread}. Orbit will try again. If the read \
                     keeps failing: {by_hand}"
                )
            }
        }
        None => "The merge was not sent because the task is held. Release the hold so Orbit can \
                 try again."
            .to_string(),
    }
}

/// Nonempty recorded members that are not task ids, joined for the card.
fn malformed_recorded_members(rt: &Run, run_id: &str) -> Option<String> {
    let run = rt.stored().stores().jobs().get_job_run(run_id).ok()??;
    let members = run
        .input
        .as_ref()
        .map(carried_task_ids)
        .unwrap_or_default()
        .into_iter()
        .filter(|id| !orbit_types::task::is_valid_orb_task_id(id))
        .collect::<Vec<_>>();
    (!members.is_empty()).then(|| members.join(", "))
}

/// A review task whose delivery watch saw its checks pass, but whose
/// delivery never carried completion authority, waits for an operator's
/// merge. Say so on the task, once per head.
fn record_unauthorized_follow_up(
    rt: &Stored,
    task: &Task,
    history: &[TaskHistoryEntry],
) -> Result<(), OrbitError> {
    let Some(observed) = history
        .iter()
        .rev()
        .find_map(HistoricalLandingChecksObservation::from_history_entry)
    else {
        return Ok(());
    };
    let Some(observation) = observed.observation() else {
        return Ok(());
    };
    if observation.state() != LandingChecksObservationState::Passed {
        return Ok(());
    }
    let Ok(number) = observation.pr_number().parse::<u64>() else {
        return Ok(());
    };
    record_follow_up(
        rt,
        task,
        history,
        LandingFollowUp {
            code: COMPLETION_NOT_AUTHORIZED_CODE.to_string(),
            owner: FOLLOW_UP_OWNER_OPERATOR.to_string(),
            pull_request: number,
            head_sha: observation.head_sha().map(str::to_string),
            detail: format!(
                "the checks of pull request #{number} passed, but its delivery was not \
                 authorised to complete; an operator merges it"
            ),
        },
    )
}

/// Append `follow_up` unless this code was already recorded for its head,
/// even when another reason was recorded in between. An ambiguity is written
/// again only when its set of pull requests changes, so it is judged against
/// the newest ambiguity alone.
fn record_follow_up(
    rt: &Stored,
    task: &Task,
    history: &[TaskHistoryEntry],
    follow_up: LandingFollowUp,
) -> Result<(), OrbitError> {
    let mut recorded = history
        .iter()
        .rev()
        .filter(|entry| entry.event == LANDING_FOLLOW_UP_EVENT)
        .filter_map(|entry| serde_json::from_str::<LandingFollowUp>(entry.note.as_deref()?).ok());
    let already_recorded = if follow_up.code == AMBIGUOUS_DELIVERY_CODE {
        recorded
            .find(|entry| entry.code == AMBIGUOUS_DELIVERY_CODE)
            .is_some_and(|entry| entry.detail == follow_up.detail)
    } else {
        recorded.any(|entry| entry.code == follow_up.code && entry.head_sha == follow_up.head_sha)
    };
    if already_recorded {
        return Ok(());
    }
    let note = serde_json::to_string(&follow_up)
        .map_err(|error| OrbitError::Execution(format!("landing follow-up: {error}")))?;
    rt.stores().task_records().update(
        &task.id,
        TaskRecordUpdateParams {
            actor: AUTO_LAND_ACTOR.to_string(),
            append_history: vec![
                TaskHistoryEntry::new(chrono::Utc::now(), AUTO_LAND_ACTOR, LANDING_FOLLOW_UP_EVENT)
                    .with_note(Some(note)),
            ],
            expected_status: Some(vec![TaskStatus::Review]),
            ..Default::default()
        },
    )?;
    Ok(())
}
