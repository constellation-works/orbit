//! [ORB-26860] Whether a head's required failures are base-inherited: red at
//! the head's fork point, passing on a newer base commit, and citing no file
//! the candidate changed. Only such a failure lets a delivery refresh its pull
//! request to the base tip.

use serde_json::Value;

use super::base_tip::{BaseTipQuery, base_tip_check_evidence};
use super::jobs::{concluded_stopped, job_label};
use super::log::{CheckReadGap, prerequisite_log};
use super::suspect::cites_changed_candidate;
use crate::context::HostEnvironment;

/// What the base-inherited reading decided for one head.
pub(in crate::executor::automation::vcs) enum InheritedFailure {
    /// Every required failure is base-inherited; the evidence names each
    /// failed job, the passing base job and commit, and the fork point.
    Inherited(Value),
    /// The failure is not proven base-inherited, for this reason.
    NotInherited(String),
}

/// Read whether the required failures `query` names on its head are inherited
/// from its base branch.
///
/// Inherited means all of: [`base_tip_check_evidence`] classes the set as
/// `base_refresh` (each failed job passed on a newer base commit while the
/// head's fork point conclusively failed it, no required sibling fails on the base
/// the same way, and the tip is not already in the head), and no failed job's
/// log cites a path the candidate changed against its fork point. A stopped
/// job with no log, or a log that cannot be read, proves nothing and is not
/// inherited; a throttled read defers.
pub(in crate::executor::automation::vcs) fn base_inherited_failure<H: HostEnvironment + ?Sized>(
    host: &H,
    query: BaseTipQuery<'_>,
) -> Result<InheritedFailure, CheckReadGap> {
    let BaseTipQuery {
        workspace,
        head,
        base_branch,
        deadline_ms,
        ..
    } = query;
    let Some(evidence) = base_tip_check_evidence(host, query)? else {
        return Ok(InheritedFailure::NotInherited(format!(
            "no newer commit on '{base_branch}' passes the failed required jobs that the head's \
             fork point failed"
        )));
    };
    if !evidence.is_refresh() {
        return Ok(InheritedFailure::NotInherited(format!(
            "a required job still fails on '{base_branch}' the same way, so the base has not \
             fixed it"
        )));
    }
    let Some(fork_point) = evidence.inherited_fork_point() else {
        return Ok(InheritedFailure::NotInherited(
            "the fork point has no conclusive failing job for every required failure".to_string(),
        ));
    };
    for job in evidence.failed_jobs() {
        let label = job_label(job);
        if concluded_stopped(job).is_some() {
            return Ok(InheritedFailure::NotInherited(format!(
                "'{label}' stopped without a log, so its failure cannot be attributed"
            )));
        }
        let (Some(run), Some(id)) = (job.run_id.number(), job.job_id.number()) else {
            return Ok(InheritedFailure::NotInherited(format!(
                "'{label}' has no complete job identity"
            )));
        };
        let log = match prerequisite_log(host, workspace, head, job, run, id, deadline_ms) {
            Ok(log) => log,
            Err(CheckReadGap::Deferred(deferred)) => return Err(CheckReadGap::Deferred(deferred)),
            Err(CheckReadGap::Unavailable(reason)) => {
                return Ok(InheritedFailure::NotInherited(reason));
            }
        };
        match cites_changed_candidate(
            &host.run_settings().execution.delivery,
            workspace,
            head,
            fork_point,
            &log,
        ) {
            Ok(false) => {}
            Ok(true) => {
                return Ok(InheritedFailure::NotInherited(format!(
                    "the failure of '{label}' cites a file the candidate changed"
                )));
            }
            Err(error) => {
                return Ok(InheritedFailure::NotInherited(format!(
                    "the files the failure of '{label}' cites cannot be compared with the \
                     candidate's changes: {error}"
                )));
            }
        }
    }
    Ok(InheritedFailure::Inherited(
        evidence.inherited_json(fork_point),
    ))
}
