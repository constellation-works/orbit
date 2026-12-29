use orbit_common::OrbitError;
use orbit_store::contract::{ClaimInvocation, ClaimMutation};
use orbit_types::identity::is_automation_actor;
use orbit_types::task::{
    ExternalRef, Task, TaskDecision, TaskHistoryEntry, TaskStatus, push_external_ref_if_missing,
};
use orbit_types::workflow::handoff::ExternalMergeSettlementEvidence;
use orbit_types::workflow::{ObservedEvidence, UNMET_CRITERIA_MET_BY_PIPELINE_EVENT};

use super::base_ci_scope::explain_missing_scope;
use super::candidate::{Candidate, DeliveryLanding, RevokedHandoff};
use super::candidate::{
    SettlementStage, delivery_target_branch, merged_evidence, proven_while_held,
    recorded_pre_merge, settlement_candidate, settlement_hold_detail, settlement_met,
};
use super::handoff::{
    check_handoff_fences, external_handoff_settlement_context, stopped_handoff_evidence,
};
use super::interrupted::write_hold;
use super::model::{BacklogDelivery, ExternalMergeSettlement, HeadObservedEvidence};
use super::refusal::{
    MERGE_SETTLEMENT_REFUSED_EVENT, MergeSettlementRefusal, MergeSettlementRefusalCode,
    SweepMergeError,
};
use super::rescued::check_recovered_merge;
use super::reviewed_merge::{review_close_note, unreleased};
use super::{refusal, rescued};
use crate::app::port::TaskJob;
use crate::app::port::TaskReview;
use crate::app::port::TaskWorkspaceAuto;
use crate::app::task;
use crate::app::task::EXTERNAL_MERGE_SETTLED_EVENT;
use crate::app::task::SYSTEM_ACTOR_LABEL;
use crate::app::task::{
    TaskRecordUpdateParams, TaskRecords, TaskReviewPort, TaskRunReadPort, TaskWorkspaceAutoPort,
};
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::task_pr_forge::MergedPullRequest;

/// What a settlement's landing note records besides the merge.
pub(super) enum SettlementNote<'a> {
    /// An operator-rescued follower claim's merge.
    Rescued(&'a rescued::RecoveredMerge),
    /// A recorded delivery's merge. When the pull request merged at a clean
    /// base refresh, this names the verified starting head: the published
    /// head, or an accepted complete review's authenticated final candidate.
    Landing {
        delivery: &'a DeliveryLanding,
        backlog_delivery: Option<BacklogDelivery>,
    },
}

/// The mutable records used to authenticate an exact owner publication.
/// Comparing them under the write lock needs no Git or forge call.
#[derive(PartialEq, Eq)]
pub(super) struct OwnerPublicationRevision {
    publisher: Option<String>,
    run: blake3::Hash,
    history: String,
}

impl OwnerPublicationRevision {
    fn publisher(&self) -> Option<&str> {
        self.publisher.as_deref()
    }
}

pub(super) fn owner_publication_revision(
    rt: &Run,
    task: &Task,
    publisher: Option<&str>,
) -> Result<Option<OwnerPublicationRevision>, OrbitError> {
    let Some(run) = TaskJob(rt).current_publication_run_digest(task, publisher)? else {
        return Ok(None);
    };
    let history = match rt
        .stored()
        .stores()
        .task_history()
        .task_history_stamp(&task.id)?
    {
        Some(stamp) => stamp,
        None => {
            let history = serde_json::to_vec(&task::get_task_history(rt.stored(), &task.id)?)
                .map_err(|error| {
                    OrbitError::Store(format!("could not encode task history: {error}"))
                })?;
            blake3::hash(&history).to_hex().to_string()
        }
    };
    Ok(Some(OwnerPublicationRevision {
        publisher: publisher.map(str::to_owned),
        run,
        history,
    }))
}

/// Settle `candidate` from `landing`, through its revoked handoff's claim
/// when it has one, preserving structured refusal details for the sweep.
pub(super) fn write_settlement_checked(
    rt: &Run,
    candidate: &Candidate,
    landing: &DeliveryLanding,
) -> Result<ExternalMergeSettlement, SweepMergeError> {
    write_settlement_as_checked(
        rt,
        candidate,
        landing,
        None,
        &[],
        SettlementStage::PostMergeSweep,
    )
}

/// [`write_settlement_checked`] recording `actor`. `pre_merge` is post-handoff
/// evidence the caller's landing step observed on a specific pull request
/// head before it merged; settlement admits only entries matching `landing`
/// and adds the merge it verified.
pub(super) fn write_settlement_as(
    rt: &Run,
    candidate: &Candidate,
    landing: &DeliveryLanding,
    actor: Option<&str>,
    pre_merge: &[HeadObservedEvidence],
) -> Result<ExternalMergeSettlement, OrbitError> {
    write_settlement_as_checked(
        rt,
        candidate,
        landing,
        actor,
        pre_merge,
        SettlementStage::PostMerge,
    )
    .map_err(|error| {
        explain_missing_scope(
            rt,
            &candidate.task.id,
            candidate.revoked.as_ref(),
            &landing.merged,
            error,
        )
    })
}

fn write_settlement_as_checked(
    rt: &Run,
    candidate: &Candidate,
    landing: &DeliveryLanding,
    actor: Option<&str>,
    pre_merge: &[HeadObservedEvidence],
    stage: SettlementStage,
) -> Result<ExternalMergeSettlement, SweepMergeError> {
    match &candidate.revoked {
        Some(revoked) => write_revoked_handoff_settlement_checked(
            rt,
            &candidate.task,
            revoked,
            &landing.merged,
            actor,
        ),
        None => {
            let observed;
            // A manually linked delivery passes the same independent gates:
            // the link names the delivery, it never stands for its review.
            // So does a pull request a requeue preserved: its run stopped
            // before it saw the required checks pass [ORB-42822].
            let requeued = candidate.backlog_delivery.is_some();
            let pre_merge = if candidate.interrupted_completion
                || requeued
                || landing.replacement.is_some()
                || landing.manual_link.is_some()
            {
                // The sweep carries the indexed envelope of a backlog task. Its
                // review certificate binds the description it leaves out.
                let task = task::get_task(rt.stored(), &candidate.task.id)?;
                observed = super::interrupted::merged_landing_evidence(
                    rt,
                    &task,
                    &landing.merged,
                    landing.replacement.as_ref(),
                    &if requeued {
                        super::interrupted::leave_backlog_action(&candidate.task.id)
                    } else {
                        super::interrupted::approve_action(&candidate.task.id)
                    },
                )
                .map_err(|error| {
                    classify_merged_refusal(&candidate.task.id, &landing.merged, error)
                })?;
                observed.as_slice()
            } else {
                pre_merge
            };
            write_external_merge_settlement_checked(
                rt,
                &candidate.task,
                &landing.merged,
                actor,
                SettlementNote::Landing {
                    delivery: landing,
                    backlog_delivery: candidate.backlog_delivery,
                },
                pre_merge,
                stage,
            )
        }
    }
}

/// The `completion.hold` rule the merged diff of `task`'s pull request
/// matches, as a refusal says it.
fn merged_rule_hold(
    rt: &Run,
    task: &Task,
    merge: &MergedPullRequest,
) -> Result<Option<String>, OrbitError> {
    let rules = rt.base().completion_hold_rules();
    if rules.is_empty() {
        return Ok(None);
    }
    let hold = orbit_engine::merged_pull_completion_hold(
        rt.base().env(),
        rules,
        task,
        &rt.base().paths().repo_root,
        &orbit_engine::MergedPullDiff {
            head_sha: &merge.head_sha,
            merge_commit: &merge.merge_commit,
            base_branch: &merge.base_branch,
            head_branch: &merge.pull.head_branch,
            pull_request: merge.pull.number,
        },
        "external merge",
    )?;
    Ok(hold.map(|hold| hold.summary()))
}

fn classify_merged_refusal(
    task_id: &str,
    landing: &MergedPullRequest,
    error: OrbitError,
) -> SweepMergeError {
    if let OrbitError::InvalidInput(message) = &error {
        let reason = refusal::bare_reason(task_id, OrbitError::InvalidInput(message.clone()));
        return SweepMergeError::refused_with_error(
            MergeSettlementRefusal {
                code: MergeSettlementRefusalCode::SettlementRefused,
                pull_request: landing.pull.number,
                head_sha: landing.head_sha.clone(),
                merge_commit: Some(landing.merge_commit.clone()),
                reason,
            },
            error,
        );
    }
    SweepMergeError::other(error)
}

/// Record a merged-PR settlement refusal when it differs from the latest
/// refusal in `observed`'s current status episode. Returns `true` when appended.
pub(super) fn record_sweep_refusal(
    rt: &Stored,
    observed: &Task,
    refusal: &MergeSettlementRefusal,
) -> Result<bool, OrbitError> {
    let id = observed.id.as_str();
    task::with_task_write_locked(rt, id, || {
        let task = task::get_task(rt, id)?;
        if task.status != observed.status {
            return Ok(false);
        }
        let history = task::get_task_history(rt, id)?;
        let slice = refusal::history_since_status(&history, task.status);
        let already_recorded = slice
            .iter()
            .rev()
            .filter(|entry| {
                entry.event == MERGE_SETTLEMENT_REFUSED_EVENT && is_automation_actor(&entry.by)
            })
            .filter_map(|entry| {
                serde_json::from_str::<MergeSettlementRefusal>(entry.note.as_deref()?).ok()
            })
            .next()
            .is_some_and(|recorded| {
                recorded.pull_request == refusal.pull_request
                    && recorded.head_sha.eq_ignore_ascii_case(&refusal.head_sha)
                    && recorded.code == refusal.code
                    && recorded.reason == refusal.reason
            });
        if already_recorded {
            return Ok(false);
        }
        let note = serde_json::to_string(refusal).map_err(|error| {
            OrbitError::Execution(format!("encode merge settlement refusal: {error}"))
        })?;
        rt.stores().task_records().update(
            id,
            TaskRecordUpdateParams {
                actor: SYSTEM_ACTOR_LABEL.to_string(),
                append_history: vec![
                    TaskHistoryEntry::new(
                        chrono::Utc::now(),
                        SYSTEM_ACTOR_LABEL,
                        MERGE_SETTLEMENT_REFUSED_EVENT,
                    )
                    .with_note(Some(note)),
                ],
                expected_status: Some(vec![observed.status]),
                ..TaskRecordUpdateParams::default()
            },
        )?;
        Ok(true)
    })
}

/// Settle `observed` and its revoked handoff's claim from `landing` in one
/// owner store write: the claim ends `revoked` and the task moves
/// `review → done` with the landing note. The store rechecks, inside that
/// write, the claim's phase and the task's status, the handoff's revoked
/// authority, its candidate PR and landing branch, a dispatched landing
/// attempt and an unresolved merge intent, so a refused write leaves the
/// claim handed off and the task in review.
///
/// A handoff whose landing stopped under standing authority ends `landed`
/// instead. Once its merged head is verified, the evidence its report owes is
/// read and passed to that write, which weighs the report as it then stands.
fn write_revoked_handoff_settlement_checked(
    rt: &Run,
    observed: &Task,
    revoked: &RevokedHandoff,
    landing: &MergedPullRequest,
    actor: Option<&str>,
) -> Result<ExternalMergeSettlement, SweepMergeError> {
    let id = observed.id.as_str();
    let number = landing.pull.number;
    let (_, mut note) = landing_note(landing, None);
    note.push_str(&review_close_note(rt.stored(), id, landing)?);
    if revoked.candidate.is_some() {
        note.push_str(&format!(
            "; verified accepted candidate plus base merges at head {}",
            landing.head_sha
        ));
    }
    if let Some(live) = task::live_task_run(rt.stored(), observed) {
        return Err(SweepMergeError::other(refusal::refused(id, &live)));
    }
    let anticipated = task::get_task_history(rt.stored(), id)
        .map(|history| revoked.anticipated_evidence(&history))
        .unwrap_or_default();
    if let Some(hold) = settlement_hold_detail(rt, id, observed.status, Some(revoked), &anticipated)
    {
        return Err(SweepMergeError::refused(
            id,
            MergeSettlementRefusal {
                code: hold.code,
                pull_request: number,
                head_sha: landing.head_sha.clone(),
                merge_commit: Some(landing.merge_commit.clone()),
                reason: hold.message,
            },
        ));
    }
    task::ensure_mutation_proposals_applied(rt.stored(), observed).map_err(|error| {
        SweepMergeError::refused(
            id,
            MergeSettlementRefusal {
                code: MergeSettlementRefusalCode::SettlementRefused,
                pull_request: number,
                head_sha: landing.head_sha.clone(),
                merge_commit: Some(landing.merge_commit.clone()),
                reason: refusal::reason(error),
            },
        )
    })?;
    task::ensure_resolves_are_workspace_local(rt.stored(), observed)?;
    let history_actor = actor.unwrap_or(SYSTEM_ACTOR_LABEL).to_string();
    let context = external_handoff_settlement_context(
        rt,
        revoked,
        landing,
        ClaimInvocation::trusted_operator(id.to_string(), revoked.claim_id.clone(), history_actor),
    )?;
    let evidence = stopped_handoff_evidence(rt, observed, revoked, landing)?;
    task::mutate_execution_claim_guarded(
        rt.host(),
        Some(&context),
        &format!(
            "external-merge:{}:{number}:{}",
            revoked.handoff_id, landing.merge_commit
        ),
        &ClaimMutation::SettleExternalMerge {
            handoff_id: revoked.handoff_id.clone(),
            pull_request: number,
            base_branch: landing.base_branch.clone(),
            merge_commit: landing.merge_commit.clone(),
            note: note.clone(),
            verified_candidate_head: revoked.candidate.as_ref().map(|_| landing.head_sha.clone()),
            observed: evidence.clone().unwrap_or_default(),
        },
        || check_handoff_fences(rt.stored(), id, evidence.as_deref(), revoked, landing),
    )
    .map_err(|error| {
        SweepMergeError::other(refusal::refused(id, &refusal::bare_reason(id, error)))
    })?;
    let task = task::get_task(rt.stored(), id)?;
    tracing::info!(
        target: "orbit.core.external_merge",
        task_id = id,
        pr = number,
        merge_commit = %landing.merge_commit,
        claim_id = %revoked.claim_id,
        "settled a revoked handoff and its task from the pull request merged outside Orbit"
    );
    task::record_resolves_side_effects(rt, observed.status, &task);
    task::close_task_prs_after_transition(rt.host(), observed.status, &task, Some(&note));
    Ok(ExternalMergeSettlement {
        task_id: task.id,
        previous_status: observed.status,
        pr_number: number,
        base_branch: landing.base_branch.clone(),
        merge_commit: landing.merge_commit.clone(),
    })
}

/// Write `observed` to `done` from `landing`, re-checking under the task
/// lock that it has not moved and that nothing of it went live since. A
/// `partial` criterion owed to the verified merge, or to `pre_merge` or
/// recorded pre-merge evidence matching `landing`'s pull request, head and
/// merge commit, is recorded met in the same write.
pub(super) fn write_external_merge_settlement_as(
    rt: &Run,
    observed: &Task,
    landing: &MergedPullRequest,
    actor: Option<&str>,
    source: SettlementNote<'_>,
    pre_merge: &[HeadObservedEvidence],
) -> Result<ExternalMergeSettlement, OrbitError> {
    write_external_merge_settlement_checked(
        rt,
        observed,
        landing,
        actor,
        source,
        pre_merge,
        SettlementStage::PostMerge,
    )
    .map_err(|error| explain_missing_scope(rt, &observed.id, None, landing, error))
}

fn write_external_merge_settlement_checked(
    rt: &Run,
    observed: &Task,
    landing: &MergedPullRequest,
    actor: Option<&str>,
    source: SettlementNote<'_>,
    pre_merge: &[HeadObservedEvidence],
    stage: SettlementStage,
) -> Result<ExternalMergeSettlement, SweepMergeError> {
    let recorded = recorded_pre_merge(rt.stored(), &observed.id);
    let mut matching_pre_merge: Vec<ObservedEvidence> = Vec::new();
    for bound in pre_merge.iter().chain(&recorded) {
        if bound.matches_landing(landing) && !matching_pre_merge.contains(bound.evidence()) {
            matching_pre_merge.push(bound.evidence().clone());
        }
    }
    let evidence: Vec<ObservedEvidence> = std::iter::once(merged_evidence(landing))
        .chain(matching_pre_merge.iter().cloned())
        .collect();
    let history_actor = actor.unwrap_or(SYSTEM_ACTOR_LABEL).to_string();
    let id = observed.id.as_str();
    let number = landing.pull.number;
    let (landed, note, rescue, backlog_delivery, delivery) = match source {
        SettlementNote::Rescued(rescue) => {
            let (landed, note) = rescue.landing_note(landing);
            (landed, note, Some(rescue), None, None)
        }
        SettlementNote::Landing {
            delivery,
            backlog_delivery,
        } => {
            let (landed, note) = landing_note(landing, Some(delivery));
            (landed, note, None, backlog_delivery, Some(delivery))
        }
    };
    let note = note + &review_close_note(rt.stored(), id, landing)?;
    let owner_revision = delivery.and_then(|d| d.owner_revision.as_ref());
    // Holds are asked in this writer, so that every route without a handoff
    // meets them. A link the operator made themself names a head they approve,
    // which answers a rule; a recorded hold or an open decision stands against
    // it. A link an agent's session wrote answers none of them.
    let rule_hold = match delivery.and_then(|d| d.manual_link.as_ref()) {
        Some(linked) if linked.by_the_operator => None,
        _ => merged_rule_hold(rt, &task::get_task(rt.stored(), id)?, landing)
            .map_err(SweepMergeError::other)?,
    };
    let mut refused_detail: Option<MergeSettlementRefusal> = None;
    let locked = task::with_task_write_locked(rt.stored(), id, || {
        let task = task::get_task(rt.stored(), id)?;
        if task.status != observed.status {
            return Err(refusal::refused(
                id,
                &format!(
                    "its status changed to '{}' after the merge was matched",
                    task.status
                ),
            ));
        }
        // The evidence was read without the lock, for this version only.
        if task.updated_at != observed.updated_at {
            return Err(refusal::refused(
                id,
                "the task changed after the merge was matched",
            ));
        }
        if let Some(live) = task::live_task_delivery(rt.stored(), &task) {
            return Err(refusal::refused(id, &live));
        }
        if let Some(replacement) = delivery.and_then(|d| d.replacement.as_ref()) {
            let review_current = match &replacement.review {
                Some(cert) => TaskReview(rt).confirm_replacement_review(&task, cert)?,
                None => true,
            };
            if !review_current
                || task.job_run_id != observed.job_run_id
                || task.job_run_machine != observed.job_run_machine
                || owner_revision.is_none()
                || owner_publication_revision(rt, &task, Some(&replacement.publisher))?.as_ref()
                    != owner_revision
            {
                return Err(refusal::refused(
                    id,
                    "replacement evidence changed during settlement",
                ));
            }
        }
        if task.status == TaskStatus::Backlog {
            // Recheck the narrow backlog exception under the write lock:
            // a later rewrite, discard or run binding must invalidate it.
            let current = settlement_candidate(
                rt,
                task.clone(),
                &TaskWorkspaceAuto(rt.stored()).live_leaf_task_ids()?,
                &matching_pre_merge,
                stage,
            )
            .map_err(|reason| refusal::refused(id, &reason))?;
            let matches_landing = match current.backlog_delivery {
                Some(BacklogDelivery::OwnerPublication(_)) => match owner_revision {
                    Some(revision) => {
                        owner_publication_revision(rt, &task, revision.publisher())?.as_ref()
                            == Some(revision)
                    }
                    None => false,
                },
                Some(BacklogDelivery::FailureHandoff(_)) => {
                    let handoff = delivery.and_then(|d| d.handoff.as_ref());
                    handoff.is_some()
                        && task::handoff_receipt(rt, &task)?.as_ref() == handoff
                        && delivery_target_branch(rt.stored(), &task) == landing.base_branch
                }
                None => false,
            };
            if current.backlog_delivery != backlog_delivery
                || task.job_run_id != observed.job_run_id
                || task.job_run_machine != observed.job_run_machine
                || !current.pr_numbers().contains(&number)
                || !matches_landing
            {
                return Err(refusal::refused(
                    id,
                    "the preserved delivery changed after the merge was matched",
                ));
            }
        }
        if let Some(rescue) = rescue {
            check_recovered_merge(rt.stored(), &task, rescue, landing)?;
        }
        if let Some(linked) = delivery.and_then(|d| d.manual_link.as_ref()) {
            // The link is the settlement's only authority: it must still
            // stand, unchanged, when the task is written.
            let standing = super::manual_link::standing_manual_link(rt, &task)
                .map_err(|reason| refusal::refused(id, &reason))?;
            if standing.as_ref() != Some(linked) {
                return Err(refusal::refused(
                    id,
                    "its manual delivery link changed after the merge was matched",
                ));
            }
        }
        let history = task::get_task_history(rt.stored(), id)?;
        let held = match write_hold(rt.stored(), &task, &history, landing)? {
            Some(why) => Some((MergeSettlementRefusalCode::SettlementRefused, why)),
            None => match rule_hold.clone() {
                Some(hold) => unreleased(rt.stored(), &task, &history, landing, hold)?
                    .map(|why| (MergeSettlementRefusalCode::ApprovalInsufficient, why)),
                None => None,
            },
        };
        if let Some((code, why)) = held {
            let error = refusal::refused(id, &why);
            refused_detail = Some(MergeSettlementRefusal {
                code,
                pull_request: number,
                head_sha: landing.head_sha.clone(),
                merge_commit: Some(landing.merge_commit.clone()),
                reason: why,
            });
            return Err(error);
        }
        if let Some(hold) = settlement_hold_detail(rt, id, task.status, None, &evidence) {
            // The merge is verified: record what it proves, keep the task in
            // its status for the criteria it does not.
            let Some(proven) = proven_while_held(rt.stored(), id, &evidence) else {
                let error = refusal::refused(id, &hold.message);
                refused_detail = Some(MergeSettlementRefusal {
                    code: hold.code,
                    pull_request: number,
                    head_sha: landing.head_sha.clone(),
                    merge_commit: Some(landing.merge_commit.clone()),
                    reason: hold.message,
                });
                return Err(error);
            };
            rt.stored().stores().task_records().update(
                id,
                TaskRecordUpdateParams {
                    actor: history_actor.clone(),
                    append_history: vec![
                        TaskHistoryEntry::new(
                            chrono::Utc::now(),
                            SYSTEM_ACTOR_LABEL,
                            UNMET_CRITERIA_MET_BY_PIPELINE_EVENT,
                        )
                        .with_note(Some(proven.note())),
                    ],
                    expected_status: Some(vec![task.status]),
                    ..TaskRecordUpdateParams::default()
                },
            )?;
            let error = refusal::refused(
                id,
                &format!("recorded {}; {}", proven.summary(), hold.message),
            );
            refused_detail = Some(MergeSettlementRefusal {
                code: hold.code,
                pull_request: number,
                head_sha: landing.head_sha.clone(),
                merge_commit: Some(landing.merge_commit.clone()),
                reason: hold.message,
            });
            return Err(error);
        }
        let met = settlement_met(rt.stored(), id, &evidence)
            .map(|met| {
                TaskHistoryEntry::new(
                    chrono::Utc::now(),
                    SYSTEM_ACTOR_LABEL,
                    UNMET_CRITERIA_MET_BY_PIPELINE_EVENT,
                )
                .with_note(Some(met.note()))
            })
            .into_iter()
            .collect();
        if let Err(error) = task::ensure_mutation_proposals_applied(rt.stored(), &task) {
            let reason = refusal::reason(error);
            let error = refusal::refused(id, &reason);
            refused_detail = Some(MergeSettlementRefusal {
                code: MergeSettlementRefusalCode::SettlementRefused,
                pull_request: number,
                head_sha: landing.head_sha.clone(),
                merge_commit: Some(landing.merge_commit.clone()),
                reason,
            });
            return Err(error);
        }
        task::ensure_resolves_are_workspace_local(rt.stored(), &task)?;
        let mut external_refs = task.external_refs.clone();
        push_external_ref_if_missing(
            &mut external_refs,
            ExternalRef::github_pr(number.to_string())?,
        );
        let execution_summary = task
            .execution_summary
            .trim()
            .is_empty()
            .then(|| format!("Delivered by {landed}."));
        let updated = rt.stored().stores().task_records().update(
            id,
            TaskRecordUpdateParams {
                actor: history_actor.clone(),
                execution_summary,
                status: Some(TaskStatus::Done),
                external_refs: Some(external_refs),
                status_event: Some(EXTERNAL_MERGE_SETTLED_EVENT.to_string()),
                status_note: Some(note.clone()),
                status_decision: Some(TaskDecision::ExternalMergeSettled(
                    ExternalMergeSettlementEvidence {
                        pr_number: number,
                        base_branch: landing.base_branch.clone(),
                        merge_commit: landing.merge_commit.clone(),
                    },
                )),
                append_history: met,
                expected_status: Some(vec![task.status]),
                ..TaskRecordUpdateParams::default()
            },
        )?;
        Ok(updated)
    });
    let task = match locked {
        Ok(task) => task,
        Err(error) => {
            return Err(match refused_detail {
                Some(refusal) => SweepMergeError::refused_with_error(refusal, error),
                None => SweepMergeError::other(error),
            });
        }
    };
    tracing::info!(
        target: "orbit.core.external_merge",
        task_id = id,
        pr = number,
        merge_commit = %landing.merge_commit,
        from = %observed.status,
        "settled a task from its delivery pull request merged outside Orbit"
    );
    task::record_resolves_side_effects(rt, observed.status, &task);
    task::close_task_prs_after_transition(rt.host(), observed.status, &task, Some(&note));
    Ok(ExternalMergeSettlement {
        task_id: task.id,
        previous_status: observed.status,
        pr_number: number,
        base_branch: landing.base_branch.clone(),
        merge_commit: landing.merge_commit.clone(),
    })
}

/// How the task landed (`pull request #N, merged into B at T as C outside Orbit`),
/// and the landing note its settlement records. A merge at a verified clean
/// base refresh of the published head, or of an accepted complete review's
/// authenticated final candidate, names both heads. The merged head is the
/// delivered candidate.
fn landing_note(
    landing: &MergedPullRequest,
    delivery: Option<&DeliveryLanding>,
) -> (String, String) {
    let replacement = delivery
        .and_then(|d| d.replacement.as_ref())
        .map(|proof| {
            let authority = proof.review.as_ref().map_or_else(
                || "successor publication".to_owned(),
                |cert| format!("accepted review {}", cert.attempt_id),
            );
            format!(
                " ({authority} by run {} replaced {} on base {} with {}, required checks passed)",
                proof.publisher,
                proof.recorded,
                proof.base_sha,
                delivery
                    .and_then(|d| d.refreshed_from.as_ref())
                    .unwrap_or(&landing.head_sha)
            )
        })
        .unwrap_or_default();
    let replacement = delivery
        .and_then(|d| d.manual_link.as_ref())
        .map_or(replacement, |linked| linked.landing_clause());
    let refresh = delivery
        .and_then(|d| d.refreshed_from.as_deref())
        .map(|published| {
            format!(
                " (verified head {published}; delivered head {} adds only base merges)",
                landing.head_sha
            )
        })
        .unwrap_or_default();
    let landed = format!(
        "pull request #{}{replacement}{refresh}, merged into {} at {} as {} outside Orbit",
        landing.pull.number,
        landing.base_branch,
        landing
            .merged_at
            .to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true),
        landing.merge_commit
    );
    let note = format!("settled from {landed}");
    (landed, note)
}
