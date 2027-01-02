//! Settle a task that no claim holds from its pull request's merge.

use orbit_common::OrbitError;
use orbit_store::contract::{ClaimInvocation, ClaimMutation};
use orbit_types::task::{
    ExternalRef, Task, TaskDecision, TaskHistoryEntry, TaskStatus, push_external_ref_if_missing,
};
use orbit_types::workflow::handoff::ExternalMergeSettlementEvidence;
use orbit_types::workflow::{ObservedEvidence, UNMET_CRITERIA_MET_BY_PIPELINE_EVENT};

use super::settlement::{
    check_delivery_binding, check_leftover_claim, merged_rule_hold, unreadable_hold_rule,
};
use super::verified_close::{check_verified_close, classify_merged_refusal, verified_close};
use super::{SettlementNote, owner_publication_revision};
use crate::app::port::TaskWorkspaceAuto;
use crate::app::task;
use crate::app::task::EXTERNAL_MERGE_SETTLED_EVENT;
use crate::app::task::SYSTEM_ACTOR_LABEL;
use crate::app::task::external_merge::base_ci_scope::explain_missing_scope;
use crate::app::task::external_merge::candidate::{
    DeliveryLanding, SettlementStage, delivery_target_branch, merged_evidence, proven_while_held,
    recorded_pre_merge, settlement_candidate, settlement_hold_detail, settlement_met,
};
use crate::app::task::external_merge::interrupted::{open_settlement_decision, write_hold};
use crate::app::task::external_merge::model::{
    BacklogDelivery, ExternalMergeSettlement, HeadObservedEvidence,
};
use crate::app::task::external_merge::refusal::{
    MergeSettlementRefusal, MergeSettlementRefusalCode, SweepMergeError,
};
use crate::app::task::external_merge::rescued::check_recovered_merge;
use crate::app::task::external_merge::{owner_approval, refusal};
use crate::app::task::{TaskRecordUpdateParams, TaskRecords, TaskWorkspaceAutoPort};
use crate::runtime::Run;
use crate::runtime::task_pr_forge::MergedPullRequest;

/// Write `observed` to `done` from `landing`, re-checking under the task
/// lock that it has not moved and that nothing of it went live since. A
/// `partial` criterion owed to the verified merge, or to `pre_merge` or
/// recorded pre-merge evidence matching `landing`'s pull request, head and
/// merge commit, is recorded met in the same write.
pub(in crate::app::task::external_merge) fn write_external_merge_settlement_as(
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

pub(super) fn write_external_merge_settlement_checked(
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
    let owner_revision = delivery.and_then(|d| d.owner_revision.as_ref());
    // Holds are asked in this writer, so that every route without a handoff
    // meets them. A link the operator made themself names a head they approve,
    // which answers a rule; a recorded hold or an open decision stands against
    // it. A link an agent's session wrote answers none of them.
    let verified = delivery.is_some_and(|delivery| delivery.head_verified);
    let manual_approved = delivery
        .and_then(|delivery| delivery.manual_link.as_ref())
        .is_some_and(|linked| linked.by_the_operator);
    let (approved, rule_hold) = if manual_approved {
        (true, None)
    } else {
        let current_task = task::get_task(rt.stored(), id)?;
        let owner_approved = verified
            && delivery.is_some_and(|delivery| delivery.owner_revision.is_some())
            && owner_approval::approved_landing(
                rt,
                &current_task,
                &task::get_task_history(rt.stored(), id)?,
                landing,
            );
        if owner_approved {
            (true, None)
        } else {
            let rule = match merged_rule_hold(rt, &current_task, landing) {
                Ok(rule) => rule,
                Err(error) if verified => Some(unreadable_hold_rule(&error)),
                Err(error) => return Err(error.into()),
            };
            (false, rule)
        }
    };
    if verified
        && let Some(claim) = task::inspect_task_execution_claims(rt.stored(), id)?
            .into_iter()
            .find(|claim| claim.claim.phase.is_unsettled())
    {
        let check = || {
            check_verified_close(rt, observed)?;
            let task = task::get_task(rt.stored(), id)?;
            let unsettled = task::inspect_task_execution_claims(rt.stored(), id)?
                .into_iter()
                .filter(|current| current.claim.phase.is_unsettled())
                .collect::<Vec<_>>();
            let [current] = unsettled.as_slice() else {
                return Err(refusal::refused(id, "another claim now owns the task"));
            };
            if current.claim.claim_id != claim.claim.claim_id
                || current.updated_at != claim.updated_at
                || current.leaf_observation != claim.leaf_observation
            {
                return Err(refusal::refused(id, "its execution claim changed"));
            }
            check_leftover_claim(rt.stored(), &task, current)?;
            check_delivery_binding(rt, &task, delivery, landing)
        };
        check().map_err(|error| classify_merged_refusal(id, landing, error))?;
        let current = task::get_task(rt.stored(), id)?;
        task::ensure_resolves_are_workspace_local(rt.stored(), &current)?;
        let history = task::get_task_history(rt.stored(), id)?;
        let close = verified_close(
            rt,
            &current,
            &history,
            landing,
            &evidence,
            approved,
            rule_hold.clone(),
        )?;
        let context = ClaimInvocation::trusted_operator(
            id.to_string(),
            claim.claim.claim_id.clone(),
            history_actor.clone(),
        )
        .with_verified_merge_close(close);
        #[cfg(feature = "test-support")]
        crate::test_support::after_merge_close_preflight();
        task::mutate_execution_claim_guarded(
            rt.host(),
            Some(&context),
            &format!("merge-close:{}", landing.merge_commit),
            &ClaimMutation::Recover {
                status: TaskStatus::Done,
                reason: note.clone(),
                expected_phase: claim.claim.phase,
                observed_updated_at: Some(claim.updated_at.clone()),
                observed_leaf_observation: Some(claim.leaf_observation.clone()),
            },
            check,
        )
        .map_err(|error| classify_merged_refusal(id, landing, error))?;
        let task = task::get_task(rt.stored(), id)?;
        task::record_resolves_side_effects(rt, observed.status, &task);
        task::close_task_prs_after_transition(rt.host(), observed.status, &task, Some(&note));
        return Ok(ExternalMergeSettlement {
            task_id: task.id,
            previous_status: observed.status,
            pr_number: number,
            base_branch: landing.base_branch.clone(),
            merge_commit: landing.merge_commit.clone(),
        });
    }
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
        if verified {
            check_delivery_binding(rt, &task, delivery, landing)?;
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
        let history = task::get_task_history(rt.stored(), id)?;
        let held = if verified {
            open_settlement_decision(&task, &history)
                .map(|why| (MergeSettlementRefusalCode::OpenOperatorDecision, why))
        } else {
            write_hold(&task, &history)
                .map(|why| (MergeSettlementRefusalCode::SettlementRefused, why))
                .or_else(|| {
                    rule_hold
                        .clone()
                        .map(|why| (MergeSettlementRefusalCode::ApprovalInsufficient, why))
                })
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
        if !verified
            && let Some(hold) = settlement_hold_detail(rt, id, task.status, None, &evidence)
        {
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
        if !verified && let Err(error) = task::ensure_mutation_proposals_applied(rt.stored(), &task)
        {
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
        let met = if verified {
            verified_close(
                rt,
                &task,
                &history,
                landing,
                &evidence,
                approved,
                rule_hold.clone(),
            )?
            .history
        } else {
            settlement_met(rt.stored(), id, &evidence)
                .map(|met| {
                    TaskHistoryEntry::new(
                        chrono::Utc::now(),
                        SYSTEM_ACTOR_LABEL,
                        UNMET_CRITERIA_MET_BY_PIPELINE_EVENT,
                    )
                    .with_note(Some(met.note()))
                })
                .into_iter()
                .collect()
        };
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
pub(super) fn landing_note(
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
                " ({authority} by run {} replaced {} on base {} with {})",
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
