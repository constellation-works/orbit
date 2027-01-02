//! Classify failed-job logs against the candidate's base and its current tip.

use orbit_types::workflow::PrAutoFixFailedCheck;
use std::path::Path;

use super::base_update::contains;
use super::failure::{CheckFailureClass, FailedJob};
use super::jobs::{
    answers, commit_jobs, failed_step, infrastructure_evidence, job_label, same_job, unsuccessful,
};
use super::log::{CheckReadGap, DeferredLogRead, prerequisite_log};
use super::suspect::{self, BaseRecheck, UntouchedBaseEvidence};
use crate::context::HostEnvironment;
use crate::executor::automation::ci::log_signature::error_signature;
use crate::executor::automation::vcs::operations::{CiCommitJobEvidence, CiJobConclusion};

/// The jobs on one commit, or why they could not be read; read once per
/// landing attempt.
type CommitJobs = Option<Result<Vec<CiCommitJobEvidence>, String>>;

/// An inherited failure, and whether the moved base tip passes the same job.
struct Inheritance {
    why: String,
    /// True when the moved tip's same job succeeded. A failed tip read does
    /// not set this and does not turn a base-signature match inconclusive:
    /// the first update still happens, and the failure is not treated as
    /// surviving onto a passing tip.
    tip_passes: bool,
    /// The base commit that fails with the same signature, when one was read.
    red_base: Option<String>,
}

/// The commits one landing attempt classifies failed jobs against: the
/// pull request head, the candidate's base and its branch, the moved base
/// tip if any, and the base and tip jobs, each read once per attempt.
pub(in crate::executor::automation::vcs) struct BaseComparison<'a, H: ?Sized> {
    pub(in crate::executor::automation::vcs) host: &'a H,
    pub(in crate::executor::automation::vcs) workspace: &'a Path,
    pub(in crate::executor::automation::vcs) head: &'a str,
    pub(in crate::executor::automation::vcs) base: &'a str,
    pub(in crate::executor::automation::vcs) base_branch: &'a str,
    pub(in crate::executor::automation::vcs) moved_tip: Option<&'a str>,
    pub(in crate::executor::automation::vcs) deadline_ms: Option<u64>,
    pub(in crate::executor::automation::vcs) base_jobs: CommitJobs,
    pub(in crate::executor::automation::vcs) tip_jobs: CommitJobs,
}

/// The decision and evidence for one failed job whose log was read.
pub(super) struct LoggedJobClassification {
    pub(super) class: CheckFailureClass,
    pub(super) why: String,
    pub(super) tip_passes: bool,
    pub(super) red_base: Option<String>,
    pub(super) signature: String,
}

/// A hold on a failure the base already fails the same way.
pub(in crate::executor::automation::vcs) struct UnmovedRedBase {
    pub(in crate::executor::automation::vcs) reason: String,
    /// The newest base commit read failing the same way.
    pub(in crate::executor::automation::vcs) red_base: Option<String>,
    /// The head's failures the base fails the same way.
    pub(in crate::executor::automation::vcs) failures: Vec<PrAutoFixFailedCheck>,
}

/// Classify a failed job against the same rules for landing and auto-fix.
pub(super) fn classify_logged_job<H: HostEnvironment + ?Sized>(
    comparison: &mut BaseComparison<'_, H>,
    job: &CiCommitJobEvidence,
    log: &str,
) -> Result<LoggedJobClassification, Box<DeferredLogRead>> {
    let BaseComparison {
        host,
        workspace,
        head,
        base,
        base_branch,
        moved_tip,
        ..
    } = *comparison;
    let signature = error_signature(log, failed_step(job));
    let (class, why) = if let Some(evidence) = infrastructure_evidence(host, log) {
        (
            CheckFailureClass::Transient,
            format!("the log shows `{evidence}`"),
        )
    } else if signature.step_fallback {
        (
            CheckFailureClass::Inconclusive,
            "its log names no diagnostic, only the failed step".into(),
        )
    } else {
        match inherited(comparison, job, log, &signature.text) {
            Err(CheckReadGap::Deferred(deferred)) => return Err(deferred),
            Err(CheckReadGap::Unavailable(gap)) => (CheckFailureClass::Inconclusive, gap),
            Ok(Some(found)) => {
                return Ok(LoggedJobClassification {
                    class: CheckFailureClass::Inherited,
                    why: found.why,
                    tip_passes: found.tip_passes,
                    red_base: found.red_base,
                    signature: signature.text,
                });
            }
            Ok(None) => match suspect::stale_untouched_failure(
                BaseRecheck {
                    host,
                    workspace,
                    head,
                    base,
                    tip: moved_tip.unwrap_or(base),
                    base_branch,
                },
                job,
                log,
            ) {
                Ok(UntouchedBaseEvidence::Waiting(why)) => (CheckFailureClass::BaseSuspect, why),
                Ok(UntouchedBaseEvidence::PassingBaseRun) => (
                    CheckFailureClass::Flaky,
                    "a successful same-check run exists on the accepted base ancestry, and its \
                     cited files are untouched; rerun the unchanged pull-request head before \
                     attributing it to the candidate"
                        .into(),
                ),
                Err(gap) => (CheckFailureClass::Inconclusive, gap),
                Ok(UntouchedBaseEvidence::Unrelated) => (
                    CheckFailureClass::Candidate,
                    format!(
                        "base {base} does not fail it that way{}",
                        moved_tip.map_or_else(String::new, |tip| format!(
                            " and it does not pass on the current base {tip}"
                        ))
                    ),
                ),
            },
        }
    };
    Ok(LoggedJobClassification {
        class,
        why,
        tip_passes: false,
        red_base: None,
        signature: signature.text,
    })
}

/// Whether every failed check on `head` is a workflow job the base already
/// fails the same way, and either `tip` has not moved past `base` or the
/// moved tip cannot yet prove whether the base fixed it.
///
/// Untouched-file suspicion and passing-base classifications do not hold
/// auto-fix: only established inheritance can suppress its repair.
///
/// `Ok(Some(hold))` is that hold: auto-fix waits and spends no repair. A
/// moved tip holds while a same job on it has not concluded, while one of
/// the failed checks has no same job there that ran to success or failure
/// (its CI skipped the job, or lists no such job yet), and while its jobs
/// cannot be read. The watcher re-reads it on the next poll, so the hold
/// ends once the tip's job concludes.
///
/// `Ok(None)` was read far enough to say this is not that hold: a
/// candidate-caused job, a runner or network failure, a check no workflow
/// job answers, or a moved tip whose same jobs all ran to success or
/// failure. A succeeded tip job is the base-refresh path, decided before
/// this one. `Err` is evidence this read could not establish: a head job
/// whose identity or log could not be read, or a classification left
/// inconclusive, such as an unreadable base job or log.
pub(in crate::executor::automation::vcs) fn unmoved_red_base<H: HostEnvironment + ?Sized>(
    mut comparison: BaseComparison<'_, H>,
    failed: &[(Option<String>, String)],
) -> Result<Option<UnmovedRedBase>, CheckReadGap> {
    let BaseComparison {
        host,
        workspace,
        head,
        base,
        moved_tip,
        deadline_ms,
        ..
    } = comparison;
    let head_jobs = commit_jobs(host, workspace, head).map_err(|error| error.to_string())?;
    let mut reasons = Vec::new();
    let mut failures = Vec::new();
    let mut red_base: Option<String> = None;
    let mut inconclusive = None;
    let mut candidate_owned = false;
    for check in failed {
        let Some(job) = head_jobs
            .iter()
            .find(|job| unsuccessful(job) && answers(job, check))
        else {
            return Ok(None);
        };
        let (Some(run_id), Some(job_id)) = (job.run_id.number(), job.job_id.number()) else {
            return Err("a failed job reported no identity".to_string().into());
        };
        let label = job_label(job);
        let log = prerequisite_log(host, workspace, head, job, run_id, job_id, deadline_ms)?;
        let LoggedJobClassification {
            class,
            why,
            red_base: found_red,
            signature,
            ..
        } = classify_logged_job(&mut comparison, job, &log).map_err(CheckReadGap::Deferred)?;
        match class {
            CheckFailureClass::Inherited => {
                reasons.push(why);
                failures.push(PrAutoFixFailedCheck {
                    check: label,
                    step: failed_step(job).to_string(),
                    signature,
                });
                // Only the base and its moved tip are read, and the tip is
                // the newer of the two.
                if red_base.is_none() || found_red.as_deref() == moved_tip {
                    red_base = found_red.or(red_base);
                }
            }
            CheckFailureClass::BaseSuspect | CheckFailureClass::Flaky => return Ok(None),
            // Only an independently source-attributed candidate overrides
            // the hold. A diagnostic-only aggregate must not cancel its
            // leaf's suspicion while dependency evidence is unproven.
            CheckFailureClass::Candidate => {
                candidate_owned |= suspect::cites_changed_candidate(
                    &host.run_settings().execution.delivery,
                    workspace,
                    head,
                    base,
                    &log,
                )
                .map_err(|error| error.to_string())?;
            }
            CheckFailureClass::Inconclusive => {
                inconclusive.get_or_insert(format!("'{label}' is inconclusive: {why}"));
            }
            _ => return Ok(None),
        }
    }
    if candidate_owned {
        return Ok(None);
    }
    if let Some(gap) = inconclusive {
        return Err(gap.into());
    }
    if reasons.is_empty() {
        return Ok(None);
    }
    // A moved tip is not the unmoved hold. It is still a hold while the tip
    // cannot prove whether the base fixed every failed check: repairing now
    // would spend an attempt on a failure the new base may already clear.
    // The landing's own branch update does not use this hold.
    if let Some(tip) = moved_tip.filter(|tip| {
        !contains(
            &host.run_settings().execution.delivery,
            workspace,
            tip,
            head,
        )
    }) {
        comparison.tip_jobs.get_or_insert_with(|| {
            commit_jobs(host, workspace, tip).map_err(|error| error.to_string())
        });
        return Ok(
            unproven_tip(&head_jobs, failed, &comparison.tip_jobs).map(|unproven| UnmovedRedBase {
                reason: format!(
                    "base_red: {} and the base branch moved to {tip}, {unproven}, so no repair \
                     agent runs on this poll",
                    reasons.join("; ")
                ),
                red_base,
                failures,
            }),
        );
    }
    Ok(Some(UnmovedRedBase {
        reason: format!(
            "base_red: {} and the base branch has not moved past it, so the base is still red \
             and no repair agent runs",
            reasons.join("; ")
        ),
        red_base,
        failures,
    }))
}

/// Why the moved tip cannot prove yet whether the base fixed the failed
/// checks, or `None` when each failed check's same job on it ran to success
/// or failure.
fn unproven_tip(
    head_jobs: &[CiCommitJobEvidence],
    failed: &[(Option<String>, String)],
    tip_jobs: &CommitJobs,
) -> Option<&'static str> {
    let Some(Ok(tip_jobs)) = tip_jobs.as_ref() else {
        return Some("whose jobs could not be read");
    };
    let mut unproven = None;
    for check in failed {
        let job = head_jobs
            .iter()
            .find(|job| unsuccessful(job) && answers(job, check))?;
        let same = tip_jobs
            .iter()
            .filter(|candidate| same_job(candidate, job))
            .collect::<Vec<_>>();
        if same.iter().any(|candidate| !job_concluded(candidate)) {
            return Some("whose same job has not concluded");
        }
        if !same.iter().any(|candidate| {
            matches!(
                candidate.conclusion.value(),
                Some(CiJobConclusion::Success | CiJobConclusion::Failure)
            )
        }) {
            unproven = Some("whose same job did not run to a result there");
        }
    }
    unproven
}

/// A job GitHub has given a conclusion. An empty or absent conclusion is
/// still running, queued, or waiting.
fn job_concluded(job: &CiCommitJobEvidence) -> bool {
    job.conclusion
        .value()
        .is_some_and(CiJobConclusion::concluded)
}

/// Whether the failure of `job`, with genuine `signature`, is the base's:
/// the same signature fails on the base commit, or the base branch moved and
/// the same job passes there. `Ok(None)` is an answer read in full; `Err`
/// names the evidence that could not be read.
fn inherited<H: HostEnvironment + ?Sized>(
    comparison: &mut BaseComparison<'_, H>,
    job: &CiCommitJobEvidence,
    log: &str,
    signature: &str,
) -> Result<Option<Inheritance>, CheckReadGap> {
    let BaseComparison {
        host,
        workspace,
        head,
        base,
        moved_tip,
        deadline_ms,
        ref mut base_jobs,
        ref mut tip_jobs,
        ..
    } = *comparison;
    let base_jobs = base_jobs
        .get_or_insert_with(|| commit_jobs(host, workspace, base).map_err(|e| e.to_string()))
        .as_ref()
        .map_err(|error| format!("the jobs on base {base} could not be read: {error}"))?;
    for candidate in base_jobs
        .iter()
        .filter(|candidate| same_job(candidate, job) && unsuccessful(candidate))
    {
        let (Some(run_id), Some(job_id)) = (candidate.run_id.number(), candidate.job_id.number())
        else {
            return Err(format!("a failed job on base {base} reported no identity").into());
        };
        let log = prerequisite_log(
            host,
            workspace,
            head,
            candidate,
            run_id,
            job_id,
            deadline_ms,
        )?;
        let found = error_signature(&log, failed_step(candidate));
        if found.step_fallback {
            return Err(format!(
                "the failed job on base {base} logs no diagnostic, only the failed step"
            )
            .into());
        }
        if found.text == signature {
            let tip_passes = moved_tip.is_some_and(|tip| {
                tip_jobs
                    .get_or_insert_with(|| {
                        commit_jobs(host, workspace, tip).map_err(|e| e.to_string())
                    })
                    .as_ref()
                    .is_ok_and(|jobs| same_job_passes(jobs, job))
            });
            return Ok(Some(Inheritance {
                why: format!("the same signature fails on base {base}"),
                tip_passes,
                red_base: Some(base.to_string()),
            }));
        }
    }
    let Some(tip) = moved_tip else {
        return Ok(None);
    };
    let tip_jobs = tip_jobs
        .get_or_insert_with(|| commit_jobs(host, workspace, tip).map_err(|e| e.to_string()))
        .as_ref()
        .map_err(|error| {
            format!("the jobs on the current base {tip} could not be read: {error}")
        })?;
    // A base-suspect failure (only untouched files cited, and the old base
    // does not fail it that way) is decided by base and PR rerun evidence:
    // leave it to `stale_untouched_failure`, which makes a passing base run
    // authorize one unchanged-head rerun. A moved-tip pass must not become an
    // inherited branch update for an untouched failure; a same-signature tip
    // failure remains inherited below.
    let untouched = suspect::is_untouched_failure(
        &host.run_settings().execution.delivery,
        workspace,
        head,
        base,
        log,
    )?;
    if same_job_passes(tip_jobs, job) {
        if untouched {
            return Ok(None);
        }
        return Ok(Some(Inheritance {
            why: format!("the base branch moved from {base} to {tip}, where it passes"),
            tip_passes: true,
            red_base: None,
        }));
    }
    if untouched {
        for candidate in tip_jobs
            .iter()
            .filter(|candidate| same_job(candidate, job) && unsuccessful(candidate))
        {
            let fresh = suspect::started_after_completion(job, candidate)
                || contains(
                    &host.run_settings().execution.delivery,
                    workspace,
                    tip,
                    head,
                );
            if !fresh {
                continue;
            }
            let (Some(run_id), Some(job_id)) =
                (candidate.run_id.number(), candidate.job_id.number())
            else {
                continue;
            };
            let tip_log = match prerequisite_log(
                host,
                workspace,
                head,
                candidate,
                run_id,
                job_id,
                deadline_ms,
            ) {
                Ok(log) => log,
                Err(CheckReadGap::Deferred(deferred)) => {
                    return Err(CheckReadGap::Deferred(deferred));
                }
                Err(CheckReadGap::Unavailable(_)) => continue,
            };
            let found = error_signature(&tip_log, failed_step(candidate));
            if !found.step_fallback && found.text == signature {
                return Ok(Some(Inheritance {
                    why: format!("the same signature fails on the current base {tip}"),
                    tip_passes: false,
                    red_base: Some(tip.to_string()),
                }));
            }
        }
    }
    Ok(None)
}

/// Whether every inherited job passes on the moved base tip. One that does
/// not keeps the post-update review stop: the base may still explain it.
pub(super) fn onto_passing_tip(jobs: &[FailedJob]) -> bool {
    jobs.iter()
        .any(|job| job.class == CheckFailureClass::Inherited)
        && jobs
            .iter()
            .filter(|job| job.class == CheckFailureClass::Inherited)
            .all(|job| job.tip_passes)
}

/// Whether any matching job reported success.
fn same_job_passes(jobs: &[CiCommitJobEvidence], job: &CiCommitJobEvidence) -> bool {
    jobs.iter().any(|candidate| {
        same_job(candidate, job) && candidate.conclusion.value() == Some(&CiJobConclusion::Success)
    })
}
