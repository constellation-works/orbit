//! Failure sets whose jobs stopped or only report a job they awaited stopping.

use orbit_common::OrbitError;
use orbit_types::workflow::CiRerunRoot;
use std::collections::BTreeSet;
use std::path::Path;

use crate::context::HostEnvironment;
use crate::executor::automation::vcs::checks::failure::CheckFailureClass;
use crate::executor::automation::vcs::checks::jobs::{job_label, unsuccessful};
use crate::executor::automation::vcs::checks::log::job_log;
use crate::executor::automation::vcs::checks::rerun_diagnostic::{CiRerunDiagnostic, CiRerunStage};
use crate::executor::automation::vcs::operations::{CiCommitJobEvidence, CiJobConclusion};

/// Jobs in `runs` whose conclusions alone are a transient stop, including a
/// failure job that only reports awaiting that stop. `None` keeps today's
/// log classification. A failure-job log that cannot be read is still an error.
pub(super) fn try_conclusion_transient<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace: &Path,
    jobs: &[CiCommitJobEvidence],
    runs: &BTreeSet<u64>,
    deadline_ms: u64,
    diagnostic: &mut CiRerunDiagnostic,
) -> Result<Option<(u64, Vec<CiRerunRoot>)>, OrbitError> {
    if runs.len() != 1 {
        return Ok(None);
    }
    let Some(run_id) = runs.iter().next().copied() else {
        return Ok(None);
    };
    let mut stopped = Vec::new();
    let mut failures = Vec::new();
    for job in jobs
        .iter()
        .filter(|job| job.run_id.number() == Some(run_id))
    {
        if !unsuccessful(job) {
            continue;
        }
        if crate::executor::automation::vcs::checks::jobs::concluded_stopped(job).is_some() {
            stopped.push(job);
        } else if job.conclusion.value() == Some(&CiJobConclusion::Failure) {
            failures.push(job);
        } else {
            return Ok(None);
        }
    }
    if stopped.is_empty() && failures.is_empty() {
        return Ok(None);
    }
    let mut roots = stopped
        .iter()
        .filter_map(|job| conclusion_root(job))
        .collect::<Vec<_>>();
    if roots.len() != stopped.len() {
        return Ok(None);
    }
    if failures.is_empty() {
        return Ok(Some((run_id, roots)));
    }
    let mut saw_timeout = false;
    let mut needs_cancelled = false;
    let mut needs_timed_out = false;
    for job in &failures {
        let (Some(run), Some(id)) = (job.run_id.number(), job.job_id.number()) else {
            return Ok(None);
        };
        diagnostic.stage = CiRerunStage::Log;
        diagnostic.run_id = Some(run);
        diagnostic.job_id = Some(id);
        let log = job_log(host, workspace, run, id, job, Some(deadline_ms))?;
        diagnostic.stage = CiRerunStage::Classification;
        let Some(signal) =
            crate::executor::automation::vcs::checks::jobs::exclusive_awaited_stop(&log)
        else {
            return Ok(None);
        };
        let signature = crate::executor::automation::ci::log_signature::error_signature(
            &log,
            crate::executor::automation::vcs::checks::jobs::failed_step(job),
        );
        if signature.step_fallback {
            return Ok(None);
        }
        match signal {
            crate::executor::automation::vcs::checks::jobs::AwaitedStop::Timeout => {
                saw_timeout = true
            }
            crate::executor::automation::vcs::checks::jobs::AwaitedStop::Cancelled => {
                needs_cancelled = true
            }
            crate::executor::automation::vcs::checks::jobs::AwaitedStop::TimedOut => {
                needs_timed_out = true
            }
        }
        roots.push(CiRerunRoot {
            job_id: id,
            check: job_label(job),
            classification: CheckFailureClass::Transient.as_str().into(),
            signature: signature.text,
        });
    }
    let have_cancelled = stopped
        .iter()
        .any(|job| job.conclusion.value() == Some(&CiJobConclusion::Cancelled));
    let have_timed_out = stopped
        .iter()
        .any(|job| job.conclusion.value() == Some(&CiJobConclusion::TimedOut));
    if (needs_cancelled && !have_cancelled) || (needs_timed_out && !have_timed_out) {
        return Ok(None);
    }
    if stopped.is_empty() && !saw_timeout {
        return Ok(None);
    }
    Ok(Some((run_id, roots)))
}

pub(super) fn conclusion_root(job: &CiCommitJobEvidence) -> Option<CiRerunRoot> {
    let conclusion = crate::executor::automation::vcs::checks::jobs::concluded_stopped(job)?;
    Some(CiRerunRoot {
        job_id: job.job_id.number()?,
        check: job_label(job),
        classification: CheckFailureClass::Transient.as_str().into(),
        signature: crate::executor::automation::vcs::checks::jobs::conclusion_signature(conclusion),
    })
}

pub(super) fn cancellation_timeout_reason(roots: &[CiRerunRoot]) -> String {
    let mut names = roots
        .iter()
        .map(|root| root.check.as_str())
        .collect::<Vec<_>>();
    names.sort_unstable();
    names.dedup();
    format!(
        "required CI jobs keep cancelling or timing out: {}",
        names.join(", ")
    )
}
