//! An operator accepts a published failure handoff without another execution.

use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_types::task::{
    ArtifactManifestFileV2, DecisionAction, DecisionAnswer, DecisionGate, DecisionOption,
    DecisionRequest, DecisionRequestState, DecisionResolution, DecisionRiskTier, ExternalRef, Task,
    TaskComment, TaskDecision, TaskHistoryEntry, TaskStatus, push_external_ref_if_missing,
};
use orbit_types::workflow::handoff::ExternalMergeSettlementEvidence;
use orbit_types::workflow::{COMPLETION_HELD_EVENT, DeliveryRefusal};

use super::answering::{
    DerivedAnswer, admit_derived_answer, decision_comment, with_derived_answer,
};
use super::query::{DecisionInputs, local_task_decision_requests};
use crate::app::port::TaskJob;
use crate::app::port::TaskReview;
use crate::app::task;
use crate::app::task::EXTERNAL_MERGE_SETTLED_EVENT;
use crate::app::task::{
    HandoffLandingReview, PullRequestMerge, PullRequestMergeAttribution, audited_forge_merge,
    clear_delivery_merge, confirm_forge_merge_base,
};
use crate::app::task::{TaskPublicationPort, TaskRecordUpdateParams, TaskRecords, TaskReviewPort};
use crate::runtime::Run;
use crate::runtime::context::ActorKind;
use crate::runtime::task_pr_forge::{PullRequestBlockers, PullRequestMergeOutcome};

/// The audit step an operator's handoff landing decision names; its row's run
/// is the run that published the handoff.
const HANDOFF_DECISION_MERGE_STEP: &str = "decision.handoff_land";

/// A landing answer admitted under the task's write lock: the request, the
/// task as it then read, and the receipt's exact candidate. Nothing is written
/// yet; [`AdmittedHandoffLanding::land_handoff_decision`] merges it with no
/// lock held.
pub(super) struct AdmittedHandoffLanding<'rt> {
    rt: &'rt Run,
    request: DecisionRequest,
    answer_id: String,
    task: Task,
    number: u64,
    head_sha: String,
    branch: String,
    run_id: String,
    /// The local inputs read under the admitting lock: the pre-merge fence
    /// admits the derived landing answer again only while they hold.
    inputs: DecisionInputs,
}

impl AdmittedHandoffLanding<'_> {
    /// Phases 2 and 3 of a landing answer; the caller holds no lock. The
    /// forge reads, preflight, completion-hold diff and the exact-head merge
    /// run unlocked, and every refusal still precedes the merge. Just before
    /// the merge, the answer is admitted again under the task lock on a fresh
    /// read, so a competing answer or task change that committed during the
    /// unlocked reads refuses the merge; the lock is released before the
    /// forge call. Completion,
    /// human sign-off and the resolution `compose` returns then share one
    /// store write under the task lock, judged again on a fresh read: the
    /// request still open and the task still `blocked`. When a concurrent
    /// task change refuses that write after the merge, the task settles from
    /// the merge through external-merge settlement and the error names the
    /// merge.
    pub(super) fn land_handoff_decision(
        self,
        compose: impl Fn() -> (DecisionResolution, TaskHistoryEntry),
    ) -> Result<(), OrbitError> {
        let Self {
            rt,
            request,
            answer_id,
            task,
            number,
            head_sha,
            branch,
            run_id,
            inputs,
        } = self;
        let repo = &rt.base().paths().repo_root;
        let forge = rt.host().task_pr_forge();
        let pull = forge
            .handoff_landing_pull_request(repo, number)
            .map_err(handoff_answer_refused)?
            .ok_or_else(|| {
                handoff_answer_refused(format!("pull request #{number} is closed or merged"))
            })?;
        if pull.draft {
            return Err(handoff_answer_refused(format!(
                "pull request #{number} is a draft"
            )));
        }
        check_handoff_landing_blockers(&pull.blockers, &head_sha, &branch)?;
        task::preflight_handoff_landing(rt, &task, &pull).map_err(handoff_answer_refused)?;
        // Reuse the publication authenticator without persisting a requeue:
        // immutable owner/task/checkpoint chain, exact PR, remote and candidate.
        TaskJob(rt)
            .failure_handoff_preservation(&task)
            .map_err(handoff_answer_refused)?;
        let hold = orbit_engine::candidate_completion_hold(
            rt.base().env(),
            rt.base().completion_hold_rules(),
            &task,
            repo,
            &pull.base_branch,
            &head_sha,
            &run_id,
        )?;
        let message = orbit_engine::compose_squash_merge_message(
            rt.base().env(),
            repo,
            std::slice::from_ref(&task),
            crate::runtime::pr_config(rt.base()),
            Some(&pull.base_branch),
            &head_sha,
            number,
        );
        #[cfg(feature = "test-support")]
        super::answer_checkpoint::notify_landing_merge();
        // Refreshed-head review may fetch the base branch. Run it before the
        // lock. The fence then re-reads local records only: the request still
        // open, the inputs the landing answer was derived from unchanged, and
        // the receipt head, certificate identity and digest still the ones
        // just judged. Nothing is written, and the lock is released before
        // the forge call.
        let reviewed = task::get_task(rt.stored(), &request.task_id)?;
        let reviewed_head = task::handoff_receipt(rt, &reviewed)?.map(|receipt| receipt.head_sha);
        let review =
            TaskReview(rt).prepare_handoff_landing_review(&reviewed, reviewed_head.as_deref())?;
        rt.stored()
            .stores()
            .tasks()
            .with_task_write_lock(&request.task_id, &mut || {
                let local = local_task_decision_requests(rt, &request.task_id)?;
                let current_inputs = local.inputs.clone();
                let derived = landing_answers(&request, &answer_id)
                    .ok()
                    .map(|(answer, _)| DerivedAnswer {
                        inputs: inputs.clone(),
                        answer: answer.clone(),
                        request: request.clone(),
                    });
                let current = admit_derived_answer(
                    local,
                    &request.task_id,
                    &request.id,
                    &answer_id,
                    derived.as_ref(),
                )?
                .ok_or_else(|| {
                    handoff_answer_refused("the decision request was withdrawn before the merge")
                })?;
                super::answering::ensure_request_answerable(&current, &answer_id)?;
                let admitted =
                    admit_handoff_landing(rt, &current, &answer_id, current_inputs, &review)?;
                if (
                    admitted.number,
                    &admitted.head_sha,
                    &admitted.branch,
                    &admitted.run_id,
                ) != (number, &head_sha, &branch, &run_id)
                {
                    return Err(handoff_answer_refused(
                        "the handoff candidate changed before the merge",
                    ));
                }
                Ok(())
            })?;
        // Immediately before the merge, the blockers and base this answer was
        // judged on are reread. GitHub conditions the merge only on the head:
        // a change in the seconds between this read and the request is not
        // detected.
        let fresh = confirm_forge_merge_base(forge, repo, number, &pull.blockers)
            .map_err(handoff_answer_refused)?;
        check_handoff_landing_blockers(&fresh, &head_sha, &branch)?;
        let clearance =
            clear_delivery_merge(rt, &task.id, Some(&run_id)).map_err(handoff_clearance_refused)?;
        let merge_commit = match audited_forge_merge(
            rt.stored(),
            forge,
            repo,
            &PullRequestMerge {
                number,
                head_sha: &head_sha,
                message: &message,
            },
            clearance,
            &PullRequestMergeAttribution {
                run_id: Some(&run_id),
                step: HANDOFF_DECISION_MERGE_STEP,
                task_id: Some(&task.id),
            },
        )? {
            PullRequestMergeOutcome::Merged { merge_commit } => merge_commit,
            PullRequestMergeOutcome::BaseModified { reason }
            | PullRequestMergeOutcome::Refused { reason }
            | PullRequestMergeOutcome::NotSent { reason } => {
                return Err(handoff_answer_refused(reason));
            }
        };
        let base_branch = &pull.base_branch;
        let note = format!(
            "settled from pull request #{number}, merged into {base_branch} as {merge_commit} by owner decision"
        );
        let mut completed = None;
        let written = rt
            .stored()
            .stores()
            .tasks()
            .with_task_write_lock(&task.id, &mut || {
                // A fresh local read: the request still open and offering the
                // landing answer the merge applied, and the task still blocked.
                // Otherwise nothing is written here and the merge settles below.
                let Some(local) = local_task_decision_requests(rt, &request.task_id)?
                    .requests
                    .into_iter()
                    .find(|candidate| candidate.id == request.id)
                    .filter(|current| current.state == DecisionRequestState::Open)
                else {
                    return Ok(());
                };
                let request = match landing_answers(&request, &answer_id) {
                    Ok((answer, _)) => with_derived_answer(local, answer, &request),
                    Err(_) => local,
                };
                let current = task::get_task(rt.stored(), &request.task_id)?;
                if current.status != TaskStatus::Blocked {
                    return Ok(());
                }
                let (resolution, answered) = compose();
                let Ok((answer, approval)) = landing_answers(&request, &resolution.answer_id)
                else {
                    return Ok(());
                };
                let actor = &resolution.answered_by;
                let mut history = vec![answered];
                if let Some(hold) = hold.clone() {
                    history.push(
                        TaskHistoryEntry::new(
                            resolution.answered_at,
                            actor.clone(),
                            COMPLETION_HELD_EVENT,
                        )
                        .with_note(Some(format!(
                            "{}; approved by the answering operator",
                            hold.summary()
                        )))
                        .with_operation_id(Some(request.id.clone()))
                        .with_decision(Some(TaskDecision::CompletionHeld(hold))),
                    );
                }
                let comment = decision_comment(
                    &request,
                    &answer.id,
                    &answer.label,
                    resolution
                        .provenance
                        .as_deref()
                        .unwrap_or("operator surface"),
                    resolution.note.as_deref(),
                    &format!(
                        "{}\nOriginal approval: {}\nOriginal approval consequence: {}\n{note}.",
                        answer.consequence, approval.label, approval.consequence
                    ),
                );
                let mut refs = current.external_refs.clone();
                push_external_ref_if_missing(
                    &mut refs,
                    ExternalRef::github_pr(number.to_string())?,
                );
                let updated = rt.stored().stores().task_records().update(
                    &current.id,
                    TaskRecordUpdateParams {
                        actor: actor.clone(),
                        execution_summary: current
                            .execution_summary
                            .trim()
                            .is_empty()
                            .then(|| format!("Delivered by {actor}: {note}.")),
                        status: Some(TaskStatus::Done),
                        external_refs: Some(refs),
                        status_event: Some(EXTERNAL_MERGE_SETTLED_EVENT.into()),
                        status_note: Some(note.clone()),
                        status_decision: Some(TaskDecision::ExternalMergeSettled(
                            ExternalMergeSettlementEvidence {
                                pr_number: number,
                                base_branch: base_branch.clone(),
                                merge_commit: merge_commit.clone(),
                            },
                        )),
                        append_history: history,
                        append_comments: vec![TaskComment {
                            actor: None,
                            at: resolution.answered_at,
                            by: actor.clone(),
                            message: comment,
                            operation_id: Some(request.id.clone()),
                        }],
                        expected_status: Some(vec![TaskStatus::Blocked]),
                        ..Default::default()
                    },
                )?;
                completed = Some((current.status, updated));
                Ok(())
            });
        if let (Ok(()), Some((previous, updated))) = (&written, &completed) {
            task::record_resolves_side_effects(rt, *previous, updated);
            task::close_task_prs_after_transition(rt.host(), *previous, updated, Some(&note));
            return Ok(());
        }
        // The merge happened; a concurrent change refused the answer's own
        // completion, so the owner-approved external-merge settlement
        // records it.
        let why = match written {
            Err(error) => error.to_string(),
            Ok(()) => "a concurrent task change superseded this answer".to_string(),
        };
        let merged = format!(
            "pull request #{number} was merged into {base_branch} as {merge_commit}, but the answer's completion write was refused ({why})"
        );
        let actor = compose().0.answered_by;
        Err(
            match task::settle_externally_merged_task_as(rt, &task.id, Some(&actor), None) {
                Ok(settled) => OrbitError::Execution(format!(
                    "{merged}; task {} settled from that merge as an external merge and decision request `{}` was not answered",
                    settled.task_id, request.id
                )),
                Err(error) => OrbitError::Execution(format!(
                    "{merged}; settling task {} from that merge was refused ({error}); settle it once the task can settle",
                    task.id
                )),
            },
        )
    }
}

/// Fold the landing answers local records decide: a stored land option is never
/// offered around the effective review policy, since only
/// [`add_handoff_landing_answers_with`] derives an open one from current
/// evidence, and a request answered by landing keeps the answer it was given.
pub(in crate::app::task) fn fold_landing_answers(requests: &mut [DecisionRequest]) {
    for request in requests
        .iter_mut()
        .filter(|request| request.gate == DecisionGate::BlockTriage)
    {
        request.answers.retain(|answer| {
            !answer
                .option
                .as_ref()
                .is_some_and(|o| o.action == Some(DecisionAction::Land))
        });
        if request
            .resolution
            .as_ref()
            .is_some_and(|resolution| resolution.answer_id == "land")
            && let Some(approval) = landing_approval(request)
        {
            push_landing_answer(request, &approval);
        }
    }
}

/// The plain requeue a landing answer stands beside, or `None` when the
/// request offers none or already has a landing answer.
fn landing_approval(request: &DecisionRequest) -> Option<DecisionAnswer> {
    if request.answers.iter().any(|answer| answer.id == "land") {
        return None;
    }
    request
        .answers
        .iter()
        .find(|answer| {
            answer.option.as_ref().is_some_and(|option| {
                option.action == Some(DecisionAction::Requeue) && option.rewrite.is_none()
            })
        })
        .cloned()
}

fn push_landing_answer(request: &mut DecisionRequest, approval: &DecisionAnswer) {
    let signoff = approval
        .option
        .as_ref()
        .map_or(approval.label.as_str(), |o| o.summary.as_str());
    request.answers.push(DecisionAnswer {
        id: "land".into(),
        label: "Approve and land".into(),
        consequence: format!(
            "{signoff}. Merge the green handoff pull request and complete the task."
        ),
        risk_tier: DecisionRiskTier::Irreversible,
        option: Some(DecisionOption {
            summary: signoff.to_string(),
            rewrite: None,
            action: Some(DecisionAction::Land),
        }),
        acts: Vec::new(),
    });
    request.risk_tier = request.risk_tier.max(DecisionRiskTier::Irreversible);
}

/// Derive the answer of each open request without changing old stored
/// requests, over requests [`fold_landing_answers`] folded. Eligibility is
/// rechecked under the task lock when the human applies it.
pub(in crate::app::task) fn add_handoff_landing_answers_with(
    rt: &Run,
    task: &Task,
    requests: &mut [DecisionRequest],
    manifest: Option<&[ArtifactManifestFileV2]>,
) -> Result<(), OrbitError> {
    for request in requests.iter_mut().filter(|request| {
        request.gate == DecisionGate::BlockTriage && request.state == DecisionRequestState::Open
    }) {
        let Some(approval) = landing_approval(request) else {
            continue;
        };
        // Landing merges a published failure handoff; without its receipt
        // there is no candidate to land, so no `land` answer is derived.
        let Some(receipt) = task::handoff_receipt(rt, task)? else {
            continue;
        };
        if TaskReview(rt).handoff_landing_review_ready(
            task,
            Some(receipt.head_sha.as_str()),
            manifest,
        )? {
            push_landing_answer(request, &approval);
        }
    }
    Ok(())
}

/// Phase 1 of a landing answer. The caller holds the task's write lock; every
/// local refusal is judged here on that fresh read, and nothing is written.
/// `inputs` is that read's digest. `review` was judged before the lock; a
/// refreshed head is accepted only while the receipt head, certificate
/// identity and digest still match it. This performs no git fetch and no
/// other remote read.
pub(super) fn admit_handoff_landing<'rt>(
    rt: &'rt Run,
    request: &DecisionRequest,
    answer_id: &str,
    inputs: DecisionInputs,
    review: &HandoffLandingReview,
) -> Result<AdmittedHandoffLanding<'rt>, OrbitError> {
    // Present for the whole admission when a test installed the probe.
    // The probe module exists only in a test-support build.
    #[cfg(feature = "test-support")]
    let _landing_lock_probe = super::answer_checkpoint::enter_handoff_landing_lock_probe();
    if rt.base().actor().kind != ActorKind::Human || rt.base().role().is_worker() {
        return Err(OrbitError::decision_refused(
            DecisionRefusalCode::CallerNotAllowed,
            "only the operator may land a failure handoff; agent sessions cannot apply this answer",
        ));
    }
    landing_answers(request, answer_id)?;
    let task = task::get_task(rt.stored(), &request.task_id)?;
    if request.gate != DecisionGate::BlockTriage || task.status != TaskStatus::Blocked {
        return Err(handoff_answer_refused(
            "the task is not blocked on a block decision",
        ));
    }
    if let Some(live) = task::unsettled_run(rt, &task)? {
        return Err(handoff_answer_refused(live));
    }
    let receipt = task::handoff_receipt(rt, &task)?
        .ok_or_else(|| handoff_answer_refused("no failure-handoff receipt binds a candidate"))?;
    if !task.spec_digest_matches(&receipt.task_spec_digest) {
        return Err(handoff_answer_refused(
            "the task specification changed after publication",
        ));
    }
    if task::get_task_history(rt.stored(), &task.id)?
        .iter()
        .any(|entry| {
            entry.event == orbit_types::task::CANDIDATE_DISCARDED_EVENT
                && entry.at >= request.raised_at
        })
    {
        return Err(handoff_answer_refused("the candidate was discarded"));
    }
    if !TaskReview(rt).confirm_handoff_landing_review(&task, Some(&receipt.head_sha), review)? {
        return Err(handoff_answer_refused(
            "required pre-landing review has not settled for this candidate; requeue it",
        ));
    }
    let number = receipt
        .pull_request
        .parse::<u64>()
        .map_err(|_| handoff_answer_refused("the receipt has no valid pull request number"))?;
    Ok(AdmittedHandoffLanding {
        rt,
        request: request.clone(),
        answer_id: answer_id.to_string(),
        task,
        number,
        head_sha: receipt.head_sha,
        branch: receipt.branch,
        run_id: receipt.run_id,
        inputs,
    })
}

/// The landing answer and the plain requeue approval it signs off.
fn landing_answers<'a>(
    request: &'a DecisionRequest,
    answer_id: &str,
) -> Result<(&'a DecisionAnswer, &'a DecisionAnswer), OrbitError> {
    let answer = request
        .answers
        .iter()
        .find(|answer| answer.id == answer_id)
        .ok_or_else(|| handoff_answer_refused("the landing option is not offered"))?;
    let approval = request
        .answers
        .iter()
        .find(|answer| {
            answer.option.as_ref().is_some_and(|option| {
                option.action == Some(DecisionAction::Requeue) && option.rewrite.is_none()
            })
        })
        .ok_or_else(|| handoff_answer_refused("no approval requeue option is offered"))?;
    Ok((answer, approval))
}

fn check_handoff_landing_blockers(
    blockers: &PullRequestBlockers,
    head_sha: &str,
    branch: &str,
) -> Result<(), OrbitError> {
    if blockers.head_sha != head_sha || blockers.pull.head_branch != branch {
        return Err(handoff_answer_refused(
            "the pull request head differs from the handoff candidate",
        ));
    }
    if blockers.conflicting {
        return Err(handoff_answer_refused(
            "the pull request conflicts with its base",
        ));
    }
    if !blockers.failed_required_checks.is_empty() || !blockers.pending_required_checks.is_empty() {
        return Err(handoff_answer_refused(format!(
            "required checks failed {:?} or are pending {:?}",
            blockers.failed_required_checks, blockers.pending_required_checks,
        )));
    }
    if let Some(detail) = task::incomplete_required_checks_reason(blockers) {
        return Err(handoff_answer_refused(detail));
    }
    Ok(())
}

pub(super) fn handoff_answer_refused(reason: impl std::fmt::Display) -> OrbitError {
    handoff_refused(DecisionRefusalCode::AnswerNotApplicable, reason)
}

/// A task hold keeps its own code: the answer still applies once the hold is
/// released or the delivery can be read.
fn handoff_clearance_refused(error: OrbitError) -> OrbitError {
    match error {
        OrbitError::DeliveryRefused {
            refusal: DeliveryRefusal::TaskHeld,
            message,
            ..
        } => handoff_refused(DecisionRefusalCode::DeliveryTaskHeld, message),
        other => other,
    }
}

fn handoff_refused(code: DecisionRefusalCode, reason: impl std::fmt::Display) -> OrbitError {
    OrbitError::decision_refused(
        code,
        format!(
            "the handoff cannot land ({reason}); nothing was applied and the request stays open"
        ),
    )
}
