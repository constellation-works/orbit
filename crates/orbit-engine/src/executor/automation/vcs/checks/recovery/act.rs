//! The second phase of failed-check recovery: plan the rerun, then route the
//! deciding class to a rerun, a branch update, a repair, a requeue or a stay.

use orbit_common::OrbitError;
use orbit_types::workflow::{CI_BASE_SUSPECT_RECLASSIFIED_EVENT, CiBaseSuspectReclassification};
use serde_json::json;
use std::cell::OnceCell;
use std::ops::ControlFlow;

use super::classify::{ClassifiedFailures, LandingChecks, classify_failed_checks, task_history};
use super::state::{CheckRecovery, CheckRecoveryStep};
use crate::context::{HandoffLandingContext, HostEnvironment, ReviewGate, RunLifecycle};
use crate::executor::automation::vcs::checks::base_update::contains;
use crate::executor::automation::vcs::checks::classify::onto_passing_tip;
use crate::executor::automation::vcs::checks::failure::{
    CheckFailureClass, FailedJob, unreadable_job_text,
};
use crate::executor::automation::vcs::checks::failure_ledger;
use crate::executor::automation::vcs::checks::jobs::describe;
use crate::executor::automation::vcs::checks::rerun::{
    CiRerunPlanInputs, CiRerunStep, RerunLanding, pending_classification_send_failure,
    plan_ci_rerun, request_classification_rerun,
};
use crate::executor::automation::vcs::checks::suspect::green_base_proof;
use crate::executor::automation::vcs::operations;
use crate::executor::automation::vcs::operations::completion_deadline::Deadline;
use crate::executor::automation::vcs::pr::PullRequestStatus;

/// The requeue evidence for a failure whose automatic repair is already spent.
const REQUEUE_OUTCOME: &str = "the automatic repair is already spent, so the owner ends the claim \
     and returns the task to the backlog, where its next run repairs this candidate";

/// The requeue evidence for a candidate failure whose repair is unspent.
const CANDIDATE_OUTCOME: &str = "the owner ends the claim and returns the task to the backlog, \
     where its next run repairs this candidate";

/// Classify the failed checks on `status`'s head and act on them.
///
/// `reason` is the failure as the landing words it. `landing_tip` is the
/// landing branch's current commit in the owner checkout.
pub(in crate::executor::automation::vcs) fn recover_failed_checks<
    H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized,
>(
    host: &H,
    context: &HandoffLandingContext,
    status: &PullRequestStatus,
    failed: &[(Option<String>, String)],
    landing_tip: Option<&str>,
    recovery: &mut CheckRecovery,
    reason: &str,
) -> Result<CheckRecoveryStep, OrbitError> {
    let workspace = &context.workspace_path;
    let (Some(head), Some(pr)) = (status.head_sha.as_deref(), status.number) else {
        return Ok(CheckRecoveryStep::Stop(format!(
            "{reason}; the failure was not classified: the pull request reported no head or \
             number"
        )));
    };
    let unclassified = |why: String| {
        CheckRecoveryStep::HoldInReview(format!(
            "{reason}; the failure was not classified ({why}), so the candidate stays in review"
        ))
    };
    let history_cell = OnceCell::new();
    let ClassifiedFailures {
        moved_tip,
        mut jobs,
        answered_checks,
        code,
        has_aggregates,
    } = match classify_failed_checks(
        host,
        LandingChecks {
            context,
            failed,
            landing_tip,
            head,
            pr,
        },
        recovery,
        &unclassified,
        &history_cell,
    )? {
        ControlFlow::Break(step) => return Ok(step),
        ControlFlow::Continue(classified) => classified,
    };
    let history = || task_history(&history_cell, host, &context.task_id);
    let planned = if has_aggregates {
        Ok(CiRerunStep::NotEligible)
    } else {
        plan_ci_rerun(
            host,
            CiRerunPlanInputs {
                workspace,
                tasks: std::slice::from_ref(&context.task_id),
                handoff: Some(&context.handoff_id),
                status,
                failed,
                base: &context.candidate.base.commit,
                tip: landing_tip.unwrap_or(&context.candidate.base.commit),
                base_branch: &context.candidate.base_branch,
                deadline_ms: recovery.deadline_ms,
                classified: Some(&jobs),
                allow_unreadable_log_rerun: false,
            },
            &context.handoff_id,
            &mut recovery.rerun_diagnostic,
        )
    };
    let planned = planned.unwrap_or_else(|error| {
        let reason = format!("CI retry evidence is unavailable: {error}");
        // A provider throttle names when the same read may repeat; it is a
        // paced hold, not a failed read.
        if error
            .private_vcs_failure()
            .is_some_and(|failure| failure.read_throttle.is_some())
        {
            CiRerunStep::Wait(reason)
        } else {
            CiRerunStep::Unreadable(reason)
        }
    });
    let mut unreadable_retry = None;
    if let CiRerunStep::Unreadable(reason) = &planned {
        let cycles = recovery
            .unreadable_rerun_cycles
            .entry(head.to_owned())
            .or_default();
        *cycles = cycles.saturating_add(1);
        if *cycles >= recovery.max_base_ci_cycles {
            unreadable_retry = Some((*cycles, reason.clone()));
        }
    } else {
        recovery.unreadable_rerun_cycles.remove(head);
    }
    match planned {
        CiRerunStep::ReservedWait(reason) => {
            return Ok(CheckRecoveryStep::WaitForCandidateRerun(reason));
        }
        CiRerunStep::Backoff(reason) | CiRerunStep::Wait(reason) => {
            return Ok(CheckRecoveryStep::WaitForBase(reason));
        }
        CiRerunStep::Unreadable(reason) if unreadable_retry.is_none() => {
            return Ok(CheckRecoveryStep::WaitForBase(reason));
        }
        CiRerunStep::Unreadable(_) => {}
        CiRerunStep::Acted { plan, answered } => {
            recovery.rerun = true;
            recovery
                .handled_checks
                .extend(answered_checks.iter().cloned());
            recovery.actions.push(format!(
                "reserved unchanged-head failed-jobs retry for run {} attempt {}",
                plan.run_id, plan.run_attempt
            ));
            return Ok(CheckRecoveryStep::Acted { answered });
        }
        CiRerunStep::SendFailed(reason) => {
            return Ok(CheckRecoveryStep::Stop(reason));
        }
        CiRerunStep::BudgetSpent(reason) | CiRerunStep::NoEditRerunFailed(reason) => {
            return Ok(CheckRecoveryStep::Stop(format!(
                "{reason}; {}",
                describe(
                    jobs.iter()
                        .map(|job| job.class)
                        .max()
                        .unwrap_or(CheckFailureClass::Candidate),
                    &jobs,
                )
            )));
        }
        CiRerunStep::NotEligible => {}
    }

    let class = jobs
        .iter()
        .map(|job| job.class)
        .max()
        .unwrap_or(CheckFailureClass::Candidate);
    let classified = describe(class, &jobs);
    let evidence = |outcome: &str| format!("{reason}; {classified}; {outcome}");

    // [ORB-21586] The unchanged-head retry stayed unreadable for the cycle
    // limit. A same-check pass on the base already shows the failure is the
    // candidate's own, so it goes to the repair path; any other class that
    // needed the retry's evidence stops naming the read failure. A candidate
    // or inherited failure keeps its own route below.
    if let Some((cycles, read_failure)) = unreadable_retry {
        let limit = recovery.max_base_ci_cycles;
        match class {
            CheckFailureClass::Flaky if context.automatic_repair_spent => {
                return Ok(CheckRecoveryStep::Requeue(evidence(&format!(
                    "a successful same-check run on the base shows the failure is the candidate's own, and the unchanged-head retry could not be read after {cycles} observation cycles (limit {limit}): {read_failure}; {REQUEUE_OUTCOME}"
                ))));
            }
            CheckFailureClass::Flaky => {
                return Ok(CheckRecoveryStep::Repair(evidence(&format!(
                    "a successful same-check run on the base shows the failure is the candidate's own, and the unchanged-head retry could not be read after {cycles} observation cycles (limit {limit}): {read_failure}; the candidate is handed to one automatic repair"
                ))));
            }
            CheckFailureClass::Candidate | CheckFailureClass::Inherited => {}
            _ => {
                return Ok(CheckRecoveryStep::Stop(evidence(&format!(
                    "its CI retry evidence could not be read after {cycles} observation cycles (limit {limit}): {read_failure}; nothing is rerun, updated or repaired and the candidate stays in review"
                ))));
            }
        }
    }

    // [model ranking §5.1] A candidate set with no evidence of its cause (no
    // job cites a changed file, none is the base's or the infrastructure's,
    // every log was read), on a head that has had no rerun, is rerun once
    // first: the second result classes it as flaky or the head's own.
    // A recorded failed send for an unattributed reservation re-enters here
    // to observe or retry under the same reservation instead of attributing
    // the original attempt. Unreadable evidence keeps its stop and spends
    // nothing.
    let pending_classification = pending_classification_send_failure(history(), head);
    if class == CheckFailureClass::Candidate
        && !has_aggregates
        && !jobs.iter().any(|job| {
            code.contains_key(&job.job_id)
                || matches!(
                    job.class,
                    CheckFailureClass::Transient
                        | CheckFailureClass::Inherited
                        | CheckFailureClass::Unknown
                        | CheckFailureClass::Inconclusive
                )
        })
        && (!failure_ledger::head_was_rerun(history(), head) || pending_classification.is_some())
    {
        match request_classification_rerun(
            host,
            RerunLanding {
                workspace,
                tasks: std::slice::from_ref(&context.task_id),
                status,
                base: &context.candidate.base.commit,
                base_branch: &context.candidate.base_branch,
                deadline_ms: recovery.deadline_ms,
            },
            Some(&context.handoff_id),
            &jobs,
            pending_classification.as_ref(),
        ) {
            Ok(CiRerunStep::Acted { plan, answered }) => {
                recovery.rerun = true;
                recovery
                    .handled_checks
                    .extend(answered_checks.iter().cloned());
                recovery.actions.push(format!(
                    "reran run {} attempt {} on the unchanged head to establish the failure's cause: {classified}",
                    plan.run_id, plan.run_attempt
                ));
                return Ok(CheckRecoveryStep::Acted { answered });
            }
            Ok(CiRerunStep::ReservedWait(reason)) => {
                return Ok(CheckRecoveryStep::WaitForCandidateRerun(reason));
            }
            Ok(CiRerunStep::Wait(reason)) => {
                return Ok(CheckRecoveryStep::WaitForBase(reason));
            }
            Ok(CiRerunStep::SendFailed(reason)) => {
                return Ok(CheckRecoveryStep::Stop(reason));
            }
            Ok(_) => {}
            Err(error) if pending_classification.is_some() => {
                tracing::warn!(
                    %error,
                    head,
                    "CI failure ledger: pending classification rerun could not be checked; \
                     waiting without attributing the original attempt"
                );
                return Ok(CheckRecoveryStep::WaitForCandidateRerun(format!(
                    "CI retry outcome is pending for head {head}; failed-send recovery could not \
                     be checked ({error}), observing without attributing the original attempt"
                )));
            }
            Err(error) => {
                tracing::warn!(%error, head, "CI failure ledger: the classification rerun was not sent; the landing keeps its route");
            }
        }
    }

    match class {
        CheckFailureClass::BaseSuspect => {
            let limit = recovery.max_base_ci_cycles;
            let mut exhausted = None;
            for job in jobs
                .iter()
                .filter(|job| job.class == CheckFailureClass::BaseSuspect)
            {
                let key = (head.to_owned(), job.label.clone(), job.signature.clone());
                let cycles = recovery.base_suspect_cycles.entry(key).or_default();
                *cycles = cycles.saturating_add(1);
                if *cycles >= limit {
                    exhausted.get_or_insert((*cycles, job.label.clone(), job.signature.clone()));
                }
            }
            if let Some((cycles, check, signature)) = exhausted {
                // [ORB-25926] Observation ended. A same-check pass on the
                // base, with no failure there, proves the base innocent: the
                // failure is the candidate's, and takes its requeue route.
                if reclassify_proven_candidates(host, context, head, pr, landing_tip, &mut jobs)? {
                    let classified = describe(CheckFailureClass::Candidate, &jobs);
                    let outcome = if context.automatic_repair_spent {
                        REQUEUE_OUTCOME
                    } else {
                        CANDIDATE_OUTCOME
                    };
                    return Ok(CheckRecoveryStep::Requeue(format!(
                        "{reason}; {classified}; {outcome}"
                    )));
                }
                Ok(CheckRecoveryStep::HoldForBase(evidence(&format!(
                    "escalated after {cycles} base CI observation cycles (limit {limit}): check '{check}' still fails with signature `{signature}` on unchanged head {head}; a matching pull_request rerun failure and a successful same-check agent-main run on the accepted base ancestry have not both been observed, so review the missing base/check evidence",
                ))))
            } else {
                Ok(CheckRecoveryStep::WaitForBase(evidence(
                    "waiting for a same-signature pull_request rerun and a successful same-check agent-main run on the accepted base ancestry; no candidate repair",
                )))
            }
        }
        CheckFailureClass::Transient => Ok(CheckRecoveryStep::HoldInReview(evidence(
            "it failed again after its one rerun, so the candidate stays in review",
        ))),
        CheckFailureClass::Inherited
            if (recovery.updated || head != context.candidate.candidate.commit)
                && onto_passing_tip(&jobs)
                && landing_tip.is_some_and(|tip| {
                    contains(
                        &host.run_settings().execution.delivery,
                        workspace,
                        tip,
                        head,
                    )
                }) =>
        {
            // An update already landed the candidate on a base tip where
            // the same job passes, so the failure that remains is the
            // candidate's. It takes one automatic repair, and a spent repair
            // requeues with the run held.
            if context.automatic_repair_spent {
                Ok(CheckRecoveryStep::Requeue(evidence(REQUEUE_OUTCOME)))
            } else {
                Ok(CheckRecoveryStep::Repair(evidence(
                    "it failed again after a branch update onto a base where the same job \
                     passes, so the candidate is handed to one automatic repair",
                )))
            }
        }
        CheckFailureClass::Inherited => {
            // Updating the branch would create an unapproved version.
            if context.approved_hold.is_some() {
                return Ok(CheckRecoveryStep::Stop(evidence(
                    "the pull request carries an approved hold, so the owner never updates \
                     the approved branch",
                )));
            }
            let Some(tip) = moved_tip.filter(|tip| {
                !contains(
                    &host.run_settings().execution.delivery,
                    workspace,
                    tip,
                    head,
                )
            }) else {
                return Ok(CheckRecoveryStep::WaitForBase(evidence(
                    "waiting for a newer passing base commit within the landing deadline; the base is still red",
                )));
            };
            // After the first update, only a same-job passing base authorizes
            // another. A newer red or unproven tip keeps waiting.
            if (recovery.updated || head != context.candidate.candidate.commit)
                && !onto_passing_tip(&jobs)
            {
                return Ok(CheckRecoveryStep::WaitForBase(evidence(
                    "waiting for the same job to pass on a newer base commit within the landing deadline",
                )));
            }
            let request = orbit_types::workflow::PrBaseUpdateReservation {
                execution: context.handoff_id.clone(),
                repository: context.candidate.repository.clone(),
                pr_number: pr.to_string(),
                head_sha: head.into(),
                head_branch: context.candidate.source_branch.clone(),
                base_branch: context.candidate.base_branch.clone(),
                base_sha: tip.into(),
                deadline_ms: recovery.deadline_ms,
                evidence: json!({"cause":"inherited","handoff_id":context.handoff_id,"candidate":context.candidate.candidate.commit,"classification":classified}),
            };
            match host.admit_handoff_base_update(&context.handoff_id, &request)? {
                orbit_types::workflow::PrBaseUpdateAdmission::Reserved => {}
                orbit_types::workflow::PrBaseUpdateAdmission::Observe(previous) => {
                    Deadline(previous.deadline_ms).remaining()?;
                    return Ok(CheckRecoveryStep::Wait);
                }
                // A spent budget waits out the deadline for the base itself to
                // recover; unreadable or invalid reservation evidence stops.
                orbit_types::workflow::PrBaseUpdateAdmission::Refused(
                    refusal @ orbit_types::workflow::PrBaseUpdateRefusal::BudgetSpent { .. },
                ) => {
                    return Ok(CheckRecoveryStep::WaitForBase(evidence(&format!(
                        "waiting within the landing deadline: {refusal}"
                    ))));
                }
                orbit_types::workflow::PrBaseUpdateAdmission::Refused(refusal) => {
                    return Ok(CheckRecoveryStep::Stop(refusal.to_string()));
                }
            }
            // The reservation survives an unknown provider reply. Re-observe
            // its actual head; never repeat the expected-head update.
            let reply = host.run_private_vcs_operation(
                operations::PR_UPDATE_BRANCH,
                json!({
                    "pr": pr.to_string(),
                    "expected_head_sha": head,
                    "workspace_path": workspace.to_string_lossy(),
                }),
            );
            recovery.updated = true;
            recovery.handled.extend(jobs.iter().map(|job| job.job_id));
            recovery.handled_checks.extend(answered_checks);
            recovery.actions.push(format!(
                "merged base tip {tip} into the pull request's branch: {classified}"
            ));
            Ok(CheckRecoveryStep::Acted {
                answered: reply.is_ok(),
            })
        }
        CheckFailureClass::Candidate if context.automatic_repair_spent => {
            Ok(CheckRecoveryStep::Requeue(evidence(REQUEUE_OUTCOME)))
        }
        CheckFailureClass::Flaky => Ok(CheckRecoveryStep::WaitForBase(evidence(
            "the unchanged-head retry has no authenticated repeated signature; no candidate repair",
        ))),
        CheckFailureClass::Candidate => Ok(CheckRecoveryStep::Requeue(evidence(CANDIDATE_OUTCOME))),
        CheckFailureClass::Inconclusive => Ok(CheckRecoveryStep::HoldInReview(evidence(
            "its evidence could not be read in full, so nothing is rerun, updated or repaired \
             and the candidate stays in review",
        ))),
        // Reachable only when every job is unknown. The early return above
        // is the same stop; this arm keeps the match exhaustive.
        CheckFailureClass::Unknown => Ok(unclassified(unreadable_job_text(&jobs))),
    }
}

/// [ORB-25926] Reclassify every base-suspect job `candidate` when the same
/// check passed on a base-branch push run at a commit containing the
/// candidate's base, with no same-check failure there or on the landing tip.
/// Each reclassification is recorded in task history with the base run, base
/// commit and check that proved the base green. Any unproven job (no such
/// pass, a red base, or an unreadable base) changes nothing, so the landing
/// keeps its base hold.
fn reclassify_proven_candidates<H: ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    context: &HandoffLandingContext,
    head: &str,
    pr: u64,
    landing_tip: Option<&str>,
    jobs: &mut [FailedJob],
) -> Result<bool, OrbitError> {
    let base = context.candidate.base.commit.as_str();
    let tip = landing_tip.unwrap_or(base);
    let mut proofs = Vec::new();
    for job in jobs
        .iter()
        .filter(|job| job.class == CheckFailureClass::BaseSuspect)
    {
        match green_base_proof(
            host,
            &context.workspace_path,
            base,
            tip,
            &context.candidate.base_branch,
            &job.label,
        ) {
            Ok(Some(proof)) => proofs.push((job.job_id, proof)),
            Ok(None) => return Ok(false),
            Err(error) => {
                tracing::warn!(%error, head, check = %job.label, "base-suspect: the base could not be proven green; the landing keeps its base hold");
                return Ok(false);
            }
        }
    }
    if proofs.is_empty() {
        return Ok(false);
    }
    for (job_id, proof) in proofs {
        let Some(job) = jobs.iter_mut().find(|job| job.job_id == job_id) else {
            continue;
        };
        let record = CiBaseSuspectReclassification {
            head: head.to_string(),
            check: job.label.clone(),
            signature: job.signature.clone(),
            from: CheckFailureClass::BaseSuspect.as_str().into(),
            to: CheckFailureClass::Candidate.as_str().into(),
            base_run_id: proof.run_id,
            base_sha: proof.base_sha.clone(),
            base_tip: proof.tip.clone(),
            pr_number: Some(pr),
        };
        let note = record
            .to_history_note()
            .map_err(|error| OrbitError::Execution(error.to_string()))?;
        host.record_handoff_landing_history(
            &context.handoff_id,
            CI_BASE_SUSPECT_RECLASSIFIED_EVENT,
            &note,
        )?;
        job.class = CheckFailureClass::Candidate;
        job.why = format!(
            "base-suspect observation ended and the same check passed on base run {} at {}, \
             which contains the candidate's base, with no same-check failure through {}; \
             reclassified as the candidate's",
            proof
                .run_id
                .map_or_else(|| "(unidentified)".to_string(), |run| run.to_string()),
            proof.base_sha,
            proof.tip,
        );
    }
    Ok(true)
}
