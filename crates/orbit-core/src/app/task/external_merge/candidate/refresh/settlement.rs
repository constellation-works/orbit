//! Select a task as a settlement or refresh candidate.

use orbit_store::TaskV2Store;
use orbit_store::contract::ClaimInspection;
use orbit_types::task::{Task, TaskStatus, reopening_hold_reason, reopening_holds};
use orbit_types::workflow::ObservedEvidence;
use std::collections::{BTreeMap, BTreeSet};

use super::handoff::{
    merged_handoff_with_claims, refresh_handoff_with_claims,
    released_claim_pull_requests_with_claims, revoked_handoff_with_claims,
};
use super::model::{
    Candidate, NO_DELIVERY_PULL_REQUEST, RevokedHandoff, SettlementClaimsCache, SettlementStage,
    merge_verified_on_write, proven_while_held, recorded_pre_merge,
};
use crate::app::port::TaskJob;
use crate::app::task;
use crate::app::task::TaskPublicationPort;
use crate::app::task::external_merge::base_ci_scope::criteria_missing_scope;
use crate::app::task::external_merge::candidate::landing::settlement_hold_detail;
use crate::app::task::external_merge::entry::backlog_delivery;
use crate::app::task::external_merge::interrupted;
use crate::app::task::external_merge::manual_link::{self, LinkedManualDelivery};
use crate::app::task::external_merge::model::{BacklogDelivery, SETTLEABLE_STATUSES};
use crate::app::task::external_merge::refusal::reason;
use crate::app::task::external_merge::refusal::{
    MergeSettlementRefusalCode, hold_refusal_already_recorded,
};
use crate::app::task::unsettled_claim_reason;
use crate::runtime::Run;
use crate::runtime::Stored;

/// The pass-shared ledger, reading it on first use. `None` when the
/// ledger cannot be read; callers keep their own failure semantics.
fn settlement_claims<'a>(
    rt: &Stored,
    cache: &'a mut SettlementClaimsCache,
) -> Option<&'a [ClaimInspection]> {
    if cache.is_none() {
        *cache = Some(rt.stores().tasks().inspect_execution_claims().ok());
    }
    cache.as_ref().and_then(|claims| claims.as_deref())
}

/// `task` as a settlement candidate, or why it is not one. `pre_merge` is
/// the post-handoff evidence the caller's landing step checks, or checked,
/// before the merge; see [`settlement_candidate_with_claims`].
pub(in crate::app::task::external_merge) fn settlement_candidate(
    rt: &Run,
    task: Task,
    carried: &BTreeSet<String>,
    pre_merge: &[ObservedEvidence],
    stage: SettlementStage,
) -> Result<Candidate, String> {
    let mut cache = None;
    settlement_candidate_with_claims(rt, task, carried, pre_merge, stage, &mut cache)
}

/// [`settlement_candidate`] reusing `cache`'s one ledger read.
///
/// Every settlement verifies the merge before it writes, so a `partial`
/// criterion owed to the merge does not refuse the candidate, nor does one
/// owed to `pre_merge` evidence, nor does a hold that leaves one of them
/// unrecorded, when `stage` is [`SettlementStage::PostMerge`]. Nor does a
/// hold refuse what the merged head's checks decide where the write reads
/// them: an interrupted completion or a preserved backlog delivery after the
/// merge, an authenticated replacement, and a linked delivery in a targeted settlement. A
/// [`SettlementStage::PreMerge`] selection refuses every hold, so a landing
/// never merges an open pull request that leaves any criterion open. The
/// write rechecks against the evidence it actually observed. A stopped
/// handoff anticipates the kinds its claim settlement reads on the merge; a
/// revoked one anticipates nothing.
pub(in crate::app::task::external_merge) fn settlement_candidate_with_claims(
    rt: &Run,
    task: Task,
    carried: &BTreeSet<String>,
    pre_merge: &[ObservedEvidence],
    stage: SettlementStage,
    claims_cache: &mut SettlementClaimsCache,
) -> Result<Candidate, String> {
    if !SETTLEABLE_STATUSES.contains(&task.status) {
        return Err(format!(
            "it is '{}'; only a blocked, in-progress, review or backlog task with a preserved delivery settles",
            task.status
        ));
    }
    if task.status == TaskStatus::Review
        && reopening_holds(&task::get_task_history(rt.stored(), &task.id).map_err(reason)?)
    {
        return Err(reopening_hold_reason(&task.id));
    }
    let backlog_delivery = if task.status == TaskStatus::Backlog {
        Some(backlog_delivery(rt, &task).map_err(reason)?)
    } else {
        None
    };
    if let Some(live) = task::live_task_run(rt.stored(), &task) {
        return Err(format!(
            "{live}; wait for its current step and check the owning run before retrying"
        ));
    }
    if carried.contains(&task.id) {
        return Err(
            "a live `run auto` leaf carries it; that run lands or fails the task itself"
                .to_string(),
        );
    }
    let claims = settlement_claims(rt.stored(), claims_cache);
    if stage == SettlementStage::PreMerge
        && matches!(backlog_delivery, Some(BacklogDelivery::OwnerPublication(_)))
        && let Some(claim) = task::unsettled_task_claim_with_claims(&task, claims)?
    {
        return Err(unsettled_claim_reason(&claim));
    }
    let revoked = merged_handoff_with_claims(
        rt.stored(),
        &task,
        claims,
        stage != SettlementStage::PreMerge,
    )?;
    let interrupted_completion =
        revoked.is_none() && interrupted::interrupted_completion(rt, &task).map_err(reason)?;
    let mut anticipated: Vec<ObservedEvidence> = match &revoked {
        Some(_) if stage == SettlementStage::PreMerge => Vec::new(),
        // Unreadable history anticipates nothing; the hold below names it.
        Some(handoff) => task::get_task_history(rt.stored(), &task.id)
            .map(|history| handoff.anticipated_evidence(&history))
            .unwrap_or_default(),
        None => std::iter::once(merge_verified_on_write())
            .chain(pre_merge.iter().cloned())
            .collect(),
    };
    // A manual link settles only a task none of these three already decides.
    let linked = if revoked.is_none() && backlog_delivery.is_none() && !interrupted_completion {
        manual_link::standing_manual_link(rt, &task)
    } else {
        Ok(None)
    };
    let has_stopped_publication = stage != SettlementStage::PreMerge
        && revoked.is_none()
        && backlog_delivery.is_none()
        && !interrupted_completion
        && TaskJob(rt)
            .stopped_publication_for_settlement(&task)
            .ok()
            .flatten()
            .is_some();
    // A publication, an accepted handoff or a standing link can verify the
    // delivered head. Ask the forge before applying the legacy criteria gate.
    if stage != SettlementStage::PreMerge
        && (revoked.is_some()
            || backlog_delivery.is_some()
            || interrupted_completion
            || has_stopped_publication
            || matches!(linked, Ok(Some(_))))
    {
        return build_settlement_candidate(
            rt,
            task,
            claims,
            backlog_delivery,
            revoked,
            interrupted_completion,
            linked,
        );
    }
    if stage != SettlementStage::PreMerge {
        revoked_handoff_with_claims(rt.stored(), &task, claims)?;
    }
    let mut hold =
        settlement_hold_detail(rt, &task.id, task.status, revoked.as_ref(), &anticipated);
    if hold.is_some() && revoked.is_none() {
        // A merge Orbit made after observing its required checks recorded
        // that evidence; the write admits it only for that same merge.
        let recorded = recorded_pre_merge(rt.stored(), &task.id);
        if !recorded.is_empty() {
            anticipated.extend(recorded.iter().map(|bound| bound.evidence().clone()));
            hold = settlement_hold_detail(rt, &task.id, task.status, None, &anticipated);
        }
    }
    if let Some(owed) = hold {
        // A held task still settles far enough to record the criteria the
        // verified merge proves, so it stays a candidate when one is unrecorded.
        // The write verifies the merge before it records anything. A landing
        // has not merged yet, so it keeps every hold.
        // A targeted settlement also goes on when the report owes base CI
        // without a scope: its refusal shows the base CI of the merge, so the
        // merge is read and verified first.
        let nothing_to_prove = stage == SettlementStage::PreMerge
            || ((revoked.is_some()
                || proven_while_held(rt.stored(), &task.id, &anticipated).is_none())
                && !(stage == SettlementStage::PostMerge
                    && owed.code == MergeSettlementRefusalCode::UnmetCriteriaHeld
                    && !criteria_missing_scope(rt.stored(), &task.id).is_empty()));
        if nothing_to_prove {
            if stage != SettlementStage::PostMergeSweep {
                return Err(owed.message);
            }
            // Keep a held task in the sweep only until this hold has been
            // recorded against its current delivery PR, so later sweeps do not
            // re-poll the forge for an already-recorded hold.
            let candidate = build_settlement_candidate(
                rt,
                task,
                claims,
                backlog_delivery,
                revoked,
                interrupted_completion,
                linked,
            )?;
            let refusal_pr = candidate.settlement_pr_numbers().first().copied();
            if refusal_pr.is_some_and(|pr| {
                task::get_task_history(rt.stored(), &candidate.task.id)
                    .map(|history| {
                        hold_refusal_already_recorded(
                            &history,
                            candidate.task.status,
                            pr,
                            None,
                            owed.code,
                            &owed.message,
                        )
                    })
                    .unwrap_or(false)
            }) {
                return Err(owed.message);
            }
            return Ok(candidate);
        }
    }
    build_settlement_candidate(
        rt,
        task,
        claims,
        backlog_delivery,
        revoked,
        interrupted_completion,
        linked,
    )
}

/// [`build_candidate`] for a settlement, which also follows `linked`, the
/// operator's manual delivery link or why it went stale. A stopped or revoked
/// handoff, a preserved backlog delivery and an interrupted completion settle
/// only from their own pull request, so they carry none. A stale link refuses
/// the task only when Orbit recorded no delivery of its own.
fn build_settlement_candidate(
    rt: &Run,
    task: Task,
    claims: Option<&[ClaimInspection]>,
    backlog_delivery: Option<BacklogDelivery>,
    revoked: Option<RevokedHandoff>,
    interrupted_completion: bool,
    linked: Result<Option<LinkedManualDelivery>, String>,
) -> Result<Candidate, String> {
    let (manual_link, stale) = match linked {
        Ok(linked) => (linked, None),
        Err(stale) => (None, Some(stale)),
    };
    let id = task.id.clone();
    build_candidate(
        rt.stored().stores().tasks(),
        task,
        claims,
        backlog_delivery,
        revoked,
        interrupted_completion,
        manual_link,
    )
    .map_err(|reason| {
        if reason != NO_DELIVERY_PULL_REQUEST {
            return reason;
        }
        stale.unwrap_or_else(|| {
            format!(
                "{reason}; when its pull request was opened by hand, an operator links it \
                 with `orbit task update {id} --delivery-pr <number> --delivery-head <commit>` \
                 (see `orbit task update --help`)"
            )
        })
    })
}

/// `task` as a refresh candidate (held/blocked or review delivery PR with
/// no live run or active claim owning it), or why it cannot be refreshed.
pub(in crate::app::task::external_merge) fn refresh_candidate(
    rt: &Stored,
    task: Task,
    carried: &BTreeSet<String>,
) -> Result<Candidate, String> {
    if !matches!(task.status, TaskStatus::Review | TaskStatus::Blocked) {
        return Err(format!(
            "it is '{}'; only a held (blocked) or review delivery task can be refreshed",
            task.status
        ));
    }
    if let Some(live) = task::live_task_run(rt, &task) {
        return Err(format!("{live}; that run owns the delivery pull request"));
    }
    if carried.contains(&task.id) {
        return Err(
            "a live `run auto` leaf carries it; that run owns the delivery pull request"
                .to_string(),
        );
    }
    let mut claims_cache = None;
    let claims = settlement_claims(rt, &mut claims_cache);
    let handoff = refresh_handoff_with_claims(rt, &task, claims)?;
    build_candidate(
        rt.stores().tasks(),
        task,
        claims,
        None,
        handoff,
        false,
        None,
    )
}

/// Assembles a candidate for `task` with its follower PRs: the single
/// revoked handoff's PR when there is one, else the released and accepted
/// claim PRs. Refuses a candidate that has no delivery PR at all, recorded
/// or linked by an operator.
fn build_candidate(
    tasks: &TaskV2Store,
    task: Task,
    claims: Option<&[ClaimInspection]>,
    backlog_delivery: Option<BacklogDelivery>,
    revoked: Option<RevokedHandoff>,
    interrupted_completion: bool,
    manual_link: Option<LinkedManualDelivery>,
) -> Result<Candidate, String> {
    let follower_prs = match &revoked {
        Some(revoked) => BTreeMap::from([(revoked.pull_request, revoked.landing_branch.clone())]),
        None => {
            let mut prs = released_claim_pull_requests_with_claims(tasks, &task.id, claims);
            prs.extend(task::accepted_handoff_pull_requests_with_claims(
                tasks, &task.id, claims,
            ));
            prs
        }
    };
    let candidate = Candidate {
        task,
        follower_prs,
        backlog_delivery,
        revoked,
        interrupted_completion,
        manual_link,
    };
    if candidate.settlement_pr_numbers().is_empty() {
        return Err(NO_DELIVERY_PULL_REQUEST.to_string());
    }
    Ok(candidate)
}
