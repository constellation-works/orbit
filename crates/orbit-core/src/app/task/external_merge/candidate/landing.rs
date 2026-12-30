//! Delivery landing, merge and hold decisions for a settlement candidate.

use orbit_common::OrbitError;
use orbit_types::task::{
    GITHUB_PR_EXTERNAL_REF_SYSTEM, Task, TaskHistoryEntry, TaskStatus,
    names_task_delivery_pull_request,
};
use orbit_types::workflow::{ConventionTemplate, ObservedEvidence, UnmetCriteriaReport};
use std::cell::OnceCell;
use std::collections::BTreeSet;

use super::refresh::{
    BlockedRecoveryContext, Candidate, DeliveryLanding, Replacement, RevokedHandoff,
    delivery_target_branch, released_claim_pull_requests_with_claims,
};
use crate::app::port;
use crate::app::port::TaskReview;
use crate::app::task;
use crate::app::task::ensure_post_deploy_criteria_met;
use crate::app::task::external_merge::manual_link;
use crate::app::task::external_merge::model::BacklogDelivery;
use crate::app::task::external_merge::persistence::owner_publication_revision;
use crate::app::task::external_merge::refusal::refused;
use crate::app::task::external_merge::refusal::{
    MergeSettlementRefusal, MergeSettlementRefusalCode, SweepMergeError,
};
use crate::app::task::{TaskPublicationPort, TaskReviewPort, TaskRunReadPort};
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::task_pr_forge::{ForgePullRequest, MergedPullRequest};

/// Typed hold reason returned by [`settlement_hold_detail`].
pub(in crate::app::task::external_merge) struct SettlementHold {
    pub(in crate::app::task::external_merge) code: MergeSettlementRefusalCode,
    pub(in crate::app::task::external_merge) message: String,
}

/// The delivery identities, or none when they cannot be read: only
/// recorded claim and accepted handoff pull requests then prove
/// themselves Orbit's.
pub(in crate::app::task::external_merge) fn settlement_authors(
    rt: &Host,
    repo_root: &std::path::Path,
) -> Vec<String> {
    task::delivery_authors(rt.base(), rt.task_pr_forge(), repo_root).unwrap_or_else(|error| {
        tracing::warn!(
            target: "orbit.core.external_merge",
            error = %error,
            "could not read the delivery identity; only recorded claim and \
             accepted handoff pull requests can settle a task"
        );
        Vec::new()
    })
}

/// Every PR Orbit recorded for `task`, whether or not it may settle: those
/// on the task and those its accepted handoffs and kept claims delivered.
pub(crate) fn recorded_pull_requests(rt: &Stored, task: &Task) -> BTreeSet<u64> {
    let claims = rt
        .stores()
        .tasks()
        .inspect_task_execution_claims(&task.id)
        .ok();
    let claims = claims.as_deref();
    let tasks = rt.stores().tasks();
    task.external_refs
        .iter()
        .filter(|reference| reference.system == GITHUB_PR_EXTERNAL_REF_SYSTEM)
        .filter_map(|reference| reference.id.parse::<u64>().ok())
        .chain(released_claim_pull_requests_with_claims(tasks, &task.id, claims).into_keys())
        .chain(
            task::accepted_handoff_pull_requests_with_claims(tasks, &task.id, claims).into_keys(),
        )
        .collect()
}

/// Whether a PR of `author` into `base` may deliver the candidate.
pub(in crate::app::task::external_merge) fn delivers_candidate(
    rt: &Stored,
    candidate: &Candidate,
    number: u64,
    author: &str,
    base: &str,
    authors: &[String],
) -> bool {
    match candidate.follower_prs.get(&number) {
        Some(landing) => base == landing,
        None => {
            candidate.revoked.is_none()
                && authors.contains(&author.to_ascii_lowercase())
                && base == delivery_target_branch(rt, &candidate.task)
        }
    }
}

/// A stopped native publication, or else the newest recorded delivery
/// that proves itself through the existing claim and author checks.
///
/// Eligible non-backlog settlement accepts the exact published head, the
/// authenticated final candidate of an accepted complete review, or a
/// verified clean base refresh of either starting point. A preserved
/// backlog owner publication accepts only its exact published head, a
/// preserved failure handoff its recorded head or a clean base refresh. Any
/// other commit on these pinned publications does not settle.
pub(in crate::app::task::external_merge) fn delivery_merge(
    rt: &Run,
    candidate: &Candidate,
    merged: &[MergedPullRequest],
    authors: &OnceCell<Vec<String>>,
) -> Result<Option<DeliveryLanding>, OrbitError> {
    delivery_merge_checked(rt, candidate, merged, authors).map_err(SweepMergeError::into_error)
}

/// Like [`delivery_merge`], retaining structured refusal details for merged
/// delivery pull requests that could not be verified so the owner sweep can
/// record them on the task.
pub(in crate::app::task::external_merge) fn delivery_merge_checked(
    rt: &Run,
    candidate: &Candidate,
    merged: &[MergedPullRequest],
    authors: &OnceCell<Vec<String>>,
) -> Result<Option<DeliveryLanding>, SweepMergeError> {
    let task = &candidate.task;
    let recorded = candidate.settlement_pr_numbers();
    let mut matching = merged
        .iter()
        .filter(|merged| recorded.contains(&merged.pull.number))
        .peekable();
    if matching.peek().is_none() {
        return Ok(None);
    }
    if let Some(linked) = &candidate.manual_link {
        // The operator's link is the only proof a hand-opened pull request
        // has: it never falls through to the delivery-identity match.
        return manual_link::linked_delivery_merge(&task.id, linked, matching);
    }
    if matches!(
        candidate.backlog_delivery,
        Some(BacklogDelivery::OwnerPublication(_))
    ) {
        let task = task::get_task(rt.stored(), &task.id)?;
        let Some(proof) = port::TaskJob(rt).stopped_publication_for_settlement(&task)? else {
            return Ok(None);
        };
        let Some(owner_revision) = owner_publication_revision(rt, &task, Some(&proof.publisher))?
        else {
            return Ok(None);
        };
        return Ok(matching
            .find(|merged| proof.matches_exact_merge(merged))
            .map(|merged| DeliveryLanding {
                owner_revision: Some(owner_revision),
                replacement: proof.replaced_head.map(|recorded| Replacement {
                    recorded,
                    publisher: proof.publisher,
                    base_sha: proof.base_sha,
                    review: None,
                }),
                ..DeliveryLanding::exact(merged.clone())
            }));
    }
    if matches!(
        candidate.backlog_delivery,
        Some(BacklogDelivery::FailureHandoff(_))
    ) {
        return failure_handoff_merge(rt, candidate, matching, authors);
    }
    if candidate.revoked.is_none()
        && candidate.backlog_delivery.is_none()
        && let Some(proof) = port::TaskJob(rt).stopped_publication_for_settlement(task)?
    {
        let number = proof.number.parse::<u64>().map_err(|_| {
            SweepMergeError::other(refused(&task.id, "publication PR number is invalid"))
        })?;
        let Some(merged) = matching.find(|merged| {
            merged.pull.number == number
                && Some(merged.url.as_str()) == proof.url.as_deref()
                && merged.pull.head_branch == proof.branch
        }) else {
            return Ok(None);
        };
        if merged.base_branch != proof.base_branch {
            return Err(wrong_target_refusal(&task.id, merged, &proof.base_branch));
        }
        let Some(revision) = owner_publication_revision(rt, task, Some(&proof.publisher))? else {
            return Err(unverified_head(
                task,
                merged,
                &proof.head,
                "the publication run is no longer current",
            ));
        };
        if !orbit_types::plugin::is_sha1_commit_id(&merged.merge_commit) {
            return Err(unverified_head(
                task,
                merged,
                &proof.head,
                "invalid merge commit",
            ));
        }
        let mut landing = DeliveryLanding::exact(merged.clone());
        landing.owner_revision = Some(revision);
        if merged.head_sha == proof.head && proof.replaced_head.is_none() {
            return Ok(Some(landing));
        }
        let verify = |head: &str| {
            orbit_engine::verify_merged_base_refresh(
                rt.base().env(),
                &rt.base().paths().repo_root,
                &orbit_engine::MergedBaseRefresh {
                    published_head: head,
                    merged_head: &merged.head_sha,
                    source_branch: &merged.pull.head_branch,
                    landing_branch: &merged.base_branch,
                    pull_request: number,
                    merge_commit: &merged.merge_commit,
                },
            )
        };
        // Prefer the authenticated publication. A clean refresh needs no
        // review exception, even when an unrelated certificate exists.
        let mut review = None;
        if merged.head_sha != proof.head {
            let mut from = proof.head.as_str();
            if let Err(error) = verify(from) {
                review = TaskReview(rt)
                    .accepted_review_candidate(task, &proof)?
                    .map(Box::new);
                let Some(cert) = review.as_ref().filter(|cert| {
                    // An older verdict cannot roll back a later push.
                    (proof.replaced_head.is_none() || cert.reviewed_candidate.commit == proof.head)
                        && (cert.final_candidate.commit == merged.head_sha
                            || verify(&cert.final_candidate.commit).is_ok())
                }) else {
                    return Err(unverified_head(task, merged, &proof.head, error));
                };
                from = &cert.final_candidate.commit;
            }
            if from != merged.head_sha {
                landing.refreshed_from = Some(from.to_owned());
            }
        }
        if review.is_some() || proof.replaced_head.is_some() {
            landing.replacement = Some(Replacement {
                recorded: if review.is_some() {
                    proof.head
                } else {
                    proof.replaced_head.unwrap_or(proof.head)
                },
                publisher: proof.publisher,
                base_sha: proof.base_sha,
                review,
            });
        }
        return Ok(Some(landing));
    }
    if candidate.interrupted_completion {
        let reason = "the interrupted run's publication could not be authenticated".to_string();
        return Err(match matching.next() {
            Some(merged) => SweepMergeError::refused(
                &task.id,
                MergeSettlementRefusal {
                    code: MergeSettlementRefusalCode::UnverifiedMergedHead,
                    pull_request: merged.pull.number,
                    head_sha: merged.head_sha.clone(),
                    merge_commit: Some(merged.merge_commit.clone()),
                    reason,
                },
            ),
            None => SweepMergeError::other(refused(&task.id, &reason)),
        });
    }
    let identified: Vec<_> = matching
        .filter(|merged| {
            names_delivery(
                &rt.base().settings().pr_settings().conventions.branch_name,
                merged,
                &task.id,
            )
        })
        .filter(|merged| {
            let authors: &[String] = if candidate.follower_prs.contains_key(&merged.pull.number) {
                &[]
            } else {
                authors.get_or_init(|| settlement_authors(rt.host(), &rt.base().paths().repo_root))
            };
            let expected = candidate
                .follower_prs
                .get(&merged.pull.number)
                .cloned()
                .unwrap_or_else(|| delivery_target_branch(rt.stored(), task));
            delivers_candidate(
                rt.stored(),
                candidate,
                merged.pull.number,
                &merged.pull.author,
                &expected,
                authors,
            )
        })
        .collect();
    let expected = |merged: &MergedPullRequest| {
        candidate
            .follower_prs
            .get(&merged.pull.number)
            .cloned()
            .unwrap_or_else(|| delivery_target_branch(rt.stored(), task))
    };
    if let Some(merged) = identified
        .iter()
        .copied()
        .filter(|merged| merged.base_branch == expected(merged))
        .max_by_key(|merged| merged.pull.number)
    {
        return Ok(Some(DeliveryLanding {
            head_verified: false,
            ..DeliveryLanding::exact(merged.clone())
        }));
    }
    if let Some(merged) = identified
        .into_iter()
        .max_by_key(|merged| merged.pull.number)
    {
        return Err(wrong_target_refusal(&task.id, merged, &expected(merged)));
    }
    Ok(None)
}

/// The merge of the pull request a failed run handed over, which a requeue
/// preserved. It delivers the head the run recorded, or a clean refresh of
/// that head from the base; the preserved record names no other content.
fn failure_handoff_merge<'a>(
    rt: &Run,
    candidate: &Candidate,
    mut matching: impl Iterator<Item = &'a MergedPullRequest>,
    authors: &OnceCell<Vec<String>>,
) -> Result<Option<DeliveryLanding>, SweepMergeError> {
    let task = &candidate.task;
    let Some(receipt) = task::handoff_receipt(rt, task)? else {
        return Ok(None);
    };
    let Some(merged) = matching.find(|merged| {
        receipt.pull_request == merged.pull.number.to_string()
            && receipt.branch == merged.pull.head_branch
    }) else {
        return Ok(None);
    };
    let base = delivery_target_branch(rt.stored(), task);
    if merged.base_branch != base {
        return Err(wrong_target_refusal(&task.id, merged, &base));
    }
    let authors =
        authors.get_or_init(|| settlement_authors(rt.host(), &rt.base().paths().repo_root));
    let (number, author) = (merged.pull.number, &merged.pull.author);
    if !delivers_candidate(rt.stored(), candidate, number, author, &base, authors) {
        return Ok(None);
    }
    let repository = manual_link::pull_request_repository(&merged.url, number);
    let matches_repository = match receipt.pull_request_url.as_deref() {
        Some(url) => url == merged.url && repository.is_some(),
        None => task::origin_repository(&rt.base().paths().repo_root)
            .zip(repository)
            .is_some_and(|(origin, repo)| origin.eq_ignore_ascii_case(&repo)),
    };
    if !orbit_types::plugin::is_sha1_commit_id(&merged.merge_commit)
        || !merged.url.starts_with("https://github.com/")
        || !matches_repository
    {
        return Err(unverified_head(
            task,
            merged,
            &receipt.head_sha,
            "invalid merge commit or pull request repository",
        ));
    }
    let mut landing = DeliveryLanding::exact(merged.clone());
    if merged.head_sha != receipt.head_sha {
        orbit_engine::verify_merged_base_refresh(
            rt.base().env(),
            &rt.base().paths().repo_root,
            &orbit_engine::MergedBaseRefresh {
                published_head: &receipt.head_sha,
                merged_head: &merged.head_sha,
                source_branch: &merged.pull.head_branch,
                landing_branch: &merged.base_branch,
                pull_request: number,
                merge_commit: &merged.merge_commit,
            },
        )
        .map_err(|error| unverified_head(task, merged, &receipt.head_sha, error))?;
        landing.refreshed_from = Some(receipt.head_sha.clone());
    }
    landing.handoff = Some(receipt);
    Ok(Some(landing))
}

fn unverified_head(
    task: &Task,
    merged: &MergedPullRequest,
    recorded: &str,
    error: impl std::fmt::Display,
) -> SweepMergeError {
    let number = merged.pull.number;
    SweepMergeError::refused(
        &task.id,
        MergeSettlementRefusal {
            code: MergeSettlementRefusalCode::UnverifiedMergedHead,
            pull_request: number,
            head_sha: merged.head_sha.clone(),
            merge_commit: Some(merged.merge_commit.clone()),
            reason: format!(
                "pull request #{number} merged, but its refreshed head could not be verified (published {recorded}, observed {}). {error}. \
                 Verify an authenticated successor publication or an accepted final review for this run and exact head, \
                 then confirm passing required checks on that head before retrying `orbit task settle-merged {}`. \
                 If proof is missing, keep the task open for operator review.",
                merged.head_sha, task.id
            ),
        },
    )
}

fn wrong_target_refusal(
    task_id: &str,
    merged: &MergedPullRequest,
    expected: &str,
) -> SweepMergeError {
    SweepMergeError::refused(
        task_id,
        MergeSettlementRefusal {
            code: MergeSettlementRefusalCode::SettlementRefused,
            pull_request: merged.pull.number,
            head_sha: merged.head_sha.clone(),
            merge_commit: Some(merged.merge_commit.clone()),
            reason: format!(
                "pull request #{} merged into {}, not its landing branch {}",
                merged.pull.number, merged.base_branch, expected
            ),
        },
    )
}

/// What differs between a stopped native run's authenticated publication
/// and the open pull request the owner is about to merge, or `None` when
/// they are the same revision or the task has no such publication. The
/// owner merges the exact published head or a verified clean base refresh
/// of that head. Settlement after a merge done elsewhere
/// ([`delivery_merge`]) also accepts the authenticated final
/// candidate of an accepted complete review, or a verified clean base
/// refresh of either that candidate or the published head.
pub(in crate::app::task::external_merge) fn stopped_publication_mismatch(
    rt: &Run,
    proof: &task::NativePublicationIdentity,
    pull: &ForgePullRequest,
    base_branch: Option<&str>,
    head_sha: &str,
) -> Option<String> {
    let mut differs = Vec::new();
    if proof.number != pull.number.to_string() {
        differs.push(format!(
            "number #{} (published #{})",
            pull.number, proof.number
        ));
    }
    if proof.branch != pull.head_branch {
        differs.push(format!(
            "branch {} (published {})",
            pull.head_branch, proof.branch
        ));
    }
    if proof.head != head_sha
        && orbit_engine::verify_refreshed_head_from_base(
            rt.base().env(),
            &rt.base().paths().repo_root,
            &proof.head,
            head_sha,
            &proof.base_branch,
            Some(&proof.branch),
            proof.number.parse::<u64>().ok(),
        )
        .is_err()
    {
        differs.push(format!(
            "head {head_sha} (published {}). Keep the PR open. Have Orbit review and \
             publish the resolved head and wait for its required checks to pass before merging",
            proof.head
        ));
    }
    if base_branch != Some(proof.base_branch.as_str()) {
        differs.push(format!(
            "base {} (published {})",
            base_branch.unwrap_or("unknown"),
            proof.base_branch
        ));
    }
    (!differs.is_empty()).then(|| differs.join(", "))
}

/// Why a delivered task stays in its status though its pull request merged,
/// or `None` when nothing holds it: it still owes criteria after deploy, or
/// its implementer handed off an acceptance criterion unmet or partly met. An
/// unreadable history or unmet-criteria report holds it too, except for an
/// unclaimed `review` task that no authorized completion has held on its
/// current report and whose newest delivery run (single-task or multi-task)
/// never carried completion authority (the operator's merge decides). Approval
/// (a `review` task only), or a later handoff that reports every criterion met,
/// releases an unclaimed task; a blocked one must first move back to work; a
/// `handed_off` claim must be recovered instead. A `partial` criterion owed to
/// evidence in `observed` does not hold.
pub(in crate::app::task::external_merge) fn settlement_hold(
    rt: &Run,
    task_id: &str,
    status: TaskStatus,
    revoked: Option<&RevokedHandoff>,
    observed: &[ObservedEvidence],
) -> Option<String> {
    settlement_hold_detail(rt, task_id, status, revoked, observed).map(|hold| hold.message)
}

/// Like [`settlement_hold`], also returning the typed refusal code so the
/// sweep can classify unmet-criteria holds separately from other holds.
pub(in crate::app::task::external_merge) fn settlement_hold_detail(
    rt: &Run,
    task_id: &str,
    status: TaskStatus,
    revoked: Option<&RevokedHandoff>,
    observed: &[ObservedEvidence],
) -> Option<SettlementHold> {
    let task = match task::get_task(rt.stored(), task_id) {
        Ok(task) => task,
        Err(error) => {
            return Some(SettlementHold {
                code: MergeSettlementRefusalCode::SettlementRefused,
                message: error.to_string(),
            });
        }
    };
    if let Err(error) = ensure_post_deploy_criteria_met(rt.stored(), &task) {
        return Some(SettlementHold {
            code: MergeSettlementRefusalCode::SettlementRefused,
            message: error.to_string(),
        });
    }
    let blocked_recovery =
        (revoked.is_none() && status == TaskStatus::Blocked).then(|| BlockedRecoveryContext {
            needs_plan: task::ensure_task_has_execution_plan(&task.id, &task.plan).is_err(),
            has_published_pr: task::run_published_through_pipeline(rt, &task).unwrap_or(false)
                || task::handoff_receipt(rt, &task).ok().flatten().is_some(),
            local_backlog_refusal: task::requeue::backlog_return_refused_locally(rt, &task)
                .map(|override_kind| override_kind.command(&task.id)),
        });
    let history = match task::get_task_history(rt.stored(), task_id) {
        Ok(history) => history,
        Err(error) => {
            let message = match revoked {
                Some(revoked) => format!(
                    "held for review: unreadable task history: {error}; {}",
                    recover_handed_off_claim_hint(&revoked.claim_id, "blocked", "to diagnose")
                ),
                None => format!("held for review: unreadable task history: {error}"),
            };
            return Some(SettlementHold {
                code: MergeSettlementRefusalCode::SettlementRefused,
                message,
            });
        }
    };
    let hold = unmet_criteria_hold(
        &history,
        &task.id,
        status,
        revoked,
        blocked_recovery.as_ref(),
        observed,
    )?;
    // The merge of a `review` task's pull request is the operator's own
    // decision when no claim owns it, no authorized completion has already held
    // it on its current report (`unmet_criteria_held`, including owner-landed
    // distributed claims and batch completions), and its newest delivery run
    // (single-task or multi-task) never carried completion authority (the owner
    // pass records `completion_not_authorized`: "an operator merges it"). The
    // hold keeps Orbit from completing a task its run or owner policy was
    // authorised to complete; it is no veto over an operator who merged the
    // pull request. A failed read keeps the hold.
    let operator_merged = status == TaskStatus::Review
        && revoked.is_none()
        && !UnmetCriteriaReport::has_completion_hold(&history)
        && matches!(
            port::TaskJob(rt).delivery_run_authorized_completion(task_id),
            Ok(false)
        );
    (!operator_merged).then_some(SettlementHold {
        code: MergeSettlementRefusalCode::UnmetCriteriaHeld,
        message: hold,
    })
}

pub(in crate::app::task::external_merge) fn recover_handed_off_claim_hint(
    claim_id: &str,
    primary_status: &str,
    detail: &str,
) -> String {
    format!(
        "recover the claim with `orbit task recover-claim {claim_id} --phase handed_off \
         --status {primary_status} --reason <reason> --request <key>` {detail}"
    )
}

/// Runnable recovery commands and prerequisites for an unclaimed `blocked` task
/// held by a readable unmet-criteria report.
fn blocked_unmet_criteria_remedy(task_id: &str, context: &BlockedRecoveryContext) -> String {
    let in_progress_remedy = if context.needs_plan {
        format!(
            "`orbit task update {task_id} --status in-progress --plan \"<plan>\"` \
             (moving from `blocked` to `in-progress` requires a non-empty execution plan)"
        )
    } else {
        format!(
            "`orbit task update {task_id} --status in-progress` \
             (requires a non-empty execution plan)"
        )
    };
    let backlog_remedy = match context.local_backlog_refusal.as_deref() {
        Some(command) if command.starts_with("orbit run cancel ") => format!(
            "cancel the active run with `{command}` before running \
             `orbit task update {task_id} --status backlog --discard-candidate`"
        ),
        Some(command) => {
            format!("`{command}` (plain `--status backlog` cannot preserve the stopped candidate)")
        }
        None if context.has_published_pr => format!(
            "`orbit task update {task_id} --status backlog --discard-candidate` \
             (or plain `--status backlog` only while its published pull request stays open with \
             passing required checks; it refuses once merged)"
        ),
        None => format!(
            "`orbit task update {task_id} --status backlog` \
             (add `--discard-candidate` to discard any preserved candidate)"
        ),
    };
    format!("{in_progress_remedy} or {backlog_remedy}")
}

/// [`unmet_criteria_hold`] for `task`, whose stopped or revoked `handoff` still
/// holds its claim, less what settlement can still observe on its merge.
pub(in crate::app::task::external_merge) fn handed_off_criteria_hold(
    history: &[TaskHistoryEntry],
    task: &Task,
    handoff: &RevokedHandoff,
) -> Option<String> {
    unmet_criteria_hold(
        history,
        &task.id,
        task.status,
        Some(handoff),
        None,
        &handoff.anticipated_evidence(history),
    )
}

/// Why the newest unmet-criteria report holds settlement, or `None` when it
/// names no criterion.
///
/// An active `handed_off` claim (`revoked.is_some()`) rejects ordinary
/// approval and cannot receive a later handoff until recovered, so the
/// suggested remedy names `orbit task recover-claim` in that state. An
/// unclaimed `blocked` task cannot be approved, so a readable shortfall
/// names runnable routes back to work with their plan and preservation
/// prerequisites; an unreadable report on an unclaimed task returns only
/// the unreadability reason. Only the criteria `observed` does not meet
/// hold, and only they are named. An operator's approval of a stopped handoff
/// accepted the shortfall it could read, as the owner landing treats it, so
/// only an unreadable report holds one.
fn unmet_criteria_hold(
    history: &[TaskHistoryEntry],
    task_id: &str,
    status: TaskStatus,
    revoked: Option<&RevokedHandoff>,
    blocked_recovery: Option<&BlockedRecoveryContext>,
    observed: &[ObservedEvidence],
) -> Option<String> {
    let current = UnmetCriteriaReport::current_unmet(history)
        .map(|report| report.and_then(|report| report.settle_with(observed).remaining));
    match current {
        Ok(None) => None,
        Ok(Some(_)) if revoked.is_some_and(|handoff| handoff.operator_approved) => None,
        Ok(Some(report)) => Some(match revoked {
            Some(revoked) => format!(
                "held for review: the implementer of run {} handed off {}; {}",
                report.run_id,
                report.summary(),
                recover_handed_off_claim_hint(
                    &revoked.claim_id,
                    "done",
                    "to accept the shortfall, or use `--status blocked` or `--status backlog` \
                     to follow it up",
                ),
            ),
            None if status == TaskStatus::Blocked => {
                let remedy = blocked_recovery
                    .map(|context| blocked_unmet_criteria_remedy(task_id, context))
                    .unwrap_or_else(|| {
                        format!(
                            "`orbit task update {task_id} --status in-progress --plan \"<plan>\"` \
                             or `orbit task update {task_id} --status backlog --discard-candidate`"
                        )
                    });
                format!(
                    "held: the implementer of run {} handed off {}; the task stays blocked, and \
                     approval applies only to a review task, so move it back to work with {} and \
                     have a later handoff report every criterion met",
                    report.run_id,
                    report.summary(),
                    remedy,
                )
            }
            None if status == TaskStatus::Review => format!(
                "held for review: the implementer of run {} handed off {}; approve the task or \
                 have a later handoff report every criterion met",
                report.run_id,
                report.summary(),
            ),
            None if status == TaskStatus::Backlog => format!(
                "held: the implementer of run {} handed off {}; the task stays backlog; start \
                 work with `orbit task update {} --status in-progress` and have a later handoff \
                 report every criterion met",
                report.run_id,
                report.summary(),
                task_id,
            ),
            None => format!(
                "held: the implementer of run {} handed off {}; the task stays {}; continue \
                 work and have a later handoff report every criterion met",
                report.run_id,
                report.summary(),
                status,
            ),
        }),
        Err(reason) => Some(match revoked {
            Some(revoked) => format!(
                "held for review: {reason}; {}",
                recover_handed_off_claim_hint(
                    &revoked.claim_id,
                    "blocked",
                    "to diagnose, or `--status done` to accept it",
                ),
            ),
            None => format!("held for review: {reason}"),
        }),
    }
}

/// Why a stopped or revoked handoff's task did not settle: its candidate PR, as the
/// forge returned it (`None` when it is not merged), is not merged, names
/// another task, or merged into another branch.
pub(in crate::app::task::external_merge) fn revoked_handoff_unmerged(
    branch_template: &ConventionTemplate,
    revoked: &RevokedHandoff,
    fetched: Option<&MergedPullRequest>,
    task_id: &str,
) -> String {
    let number = revoked.pull_request;
    if revoked.candidate.is_some() && fetched.is_none() {
        return format!(
            "{}; the handoff's pull request #{number} is not merged",
            revoked.handoff_landing_refusal()
        );
    }
    let prefix = if revoked.candidate.is_some() {
        "its authorized owner landing stopped, and"
    } else {
        "its handed-off claim's completion authority was revoked, and"
    };
    match fetched {
        None => format!(
            "{prefix} the handoff's pull request #{number} is not merged; if it will not merge, \
             recover the claim to blocked or backlog"
        ),
        Some(merged) if !names_delivery(branch_template, merged, task_id) => format!(
            "{prefix} the handoff's pull request #{number} does not name it as its delivery"
        ),
        Some(merged) => format!(
            "{prefix} the handoff's pull request #{number} merged into {}, not its landing \
             branch {}",
            merged.base_branch, revoked.landing_branch
        ),
    }
}

/// Whether `merged` is on the task's delivery branch, as `branch_template`
/// names it, and names the task.
pub(in crate::app::task::external_merge) fn names_delivery(
    branch_template: &ConventionTemplate,
    merged: &MergedPullRequest,
    task_id: &str,
) -> bool {
    names_task_delivery_pull_request(
        branch_template,
        &merged.pull.head_branch,
        &merged.pull.body,
        task_id,
    )
}
