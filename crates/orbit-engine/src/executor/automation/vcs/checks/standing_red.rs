//! Whether a recorded red-base hold still stands.
//!
//! A hold records which failures of the head its base also failed with. The
//! base's result for them can go away without the base changing: the tip's job
//! runs again, its jobs cannot be read, or a newer tip has no result yet. What
//! is left to read then is an older commit that passed the check before it
//! broke, which says nothing about the recorded failure. The hold stands until
//! a base commit that contains the recorded red ones passes the check, or the
//! head no longer fails the way the hold recorded.

use orbit_types::workflow::PrAutoFixFailedCheck;

use super::base_tip::{BaseHistory, BaseTipQuery};
use super::classify::UnmovedRedBase;
use super::jobs::{answers, commit_jobs, failed_step, job_label, unsuccessful};
use super::log::{CheckReadGap, prerequisite_log};
use crate::context::HostEnvironment;
use crate::executor::automation::ci::log_signature::error_signature;

/// The hold that still stands for the head of `query`, if one does.
///
/// Every recorded failure the head still shows, with the recorded diagnostic,
/// is judged on its own; one that no later base commit passes keeps the hold.
/// `None` when the head shows none of them, or the base passes them all.
pub(in crate::executor::automation::vcs) fn standing_red_base<H: HostEnvironment + ?Sized>(
    host: &H,
    query: BaseTipQuery<'_>,
) -> Result<Option<UnmovedRedBase>, CheckReadGap> {
    if query.recorded_failures.is_empty() {
        return Ok(None);
    }
    let jobs = commit_jobs(host, query.workspace, query.head).map_err(|error| error.to_string())?;
    let mut history = BaseHistory::new(host, query.workspace, query.base_branch);
    let mut failures = Vec::new();
    for check in query.failed {
        let Some(job) = jobs
            .iter()
            .find(|job| unsuccessful(job) && answers(job, check))
        else {
            continue;
        };
        let label = job_label(job);
        if !query
            .recorded_failures
            .iter()
            .any(|recorded| recorded.check == label)
        {
            continue;
        }
        let (Some(run), Some(id)) = (job.run_id.number(), job.job_id.number()) else {
            return Err(format!("the failed job '{label}' reported no identity").into());
        };
        let log = prerequisite_log(
            host,
            query.workspace,
            query.head,
            job,
            run,
            id,
            query.deadline_ms,
        )?;
        let failure = PrAutoFixFailedCheck {
            check: label,
            step: failed_step(job).to_string(),
            signature: error_signature(&log, failed_step(job)).text,
        };
        if query.records(&failure) && !history.passes_recorded_red(&query, job) {
            failures.push(failure);
        }
    }
    if failures.is_empty() {
        return Ok(None);
    }
    let named = failures
        .iter()
        .map(|failure| format!("'{}'", failure.check))
        .collect::<Vec<_>>()
        .join(", ");
    Ok(Some(UnmovedRedBase {
        reason: format!(
            "base_red: {named} was recorded failing on the base the same way, and no newer base \
             commit passes it yet, so no repair agent runs"
        ),
        red_base: query
            .recorded_red
            .and_then(|red| red.last())
            .map(ToOwned::to_owned),
        failures,
    }))
}
