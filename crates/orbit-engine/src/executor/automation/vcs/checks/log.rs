//! Failed-job log reads and provenance binding for landing recovery.

use orbit_common::{OrbitError, PrivateVcsFailure, PrivateVcsFailureClass, ProviderReadThrottle};
use serde_json::json;
use std::path::Path;

use super::jobs::job_label;
use super::log_cache::{self, JobLogKey};
use crate::context::HostEnvironment;
use crate::executor::automation::vcs::operations;
use crate::executor::automation::vcs::operations::{
    CiCommitJobEvidence, CiJobLogAnswer, CiLogReadThrottle,
};

/// One throttled failed-job log read, bound to the exact job it was for.
pub(in crate::executor::automation::vcs) struct DeferredLogRead {
    /// What an unreadable log reports, with the provider's own diagnostic.
    pub(in crate::executor::automation::vcs) reason: String,
    pub(in crate::executor::automation::vcs) head: String,
    pub(in crate::executor::automation::vcs) repository: Option<String>,
    pub(in crate::executor::automation::vcs) run_id: u64,
    pub(in crate::executor::automation::vcs) job_id: u64,
    pub(in crate::executor::automation::vcs) run_attempt: Option<u64>,
    pub(in crate::executor::automation::vcs) throttle: ProviderReadThrottle,
}

impl DeferredLogRead {
    pub(super) fn error(&self) -> OrbitError {
        OrbitError::PrivateVcs(Box::new(orbit_common::PrivateVcsFailure {
            operation: operations::CI_JOB_LOG.into(),
            class: orbit_common::PrivateVcsFailureClass::Other,
            message: self.reason.clone(),
            read_throttle: Some(self.throttle.clone()),
        }))
    }
}

/// A prerequisite read gap; typed throttles retain the actual read identity.
pub(in crate::executor::automation::vcs) enum CheckReadGap {
    Unavailable(String),
    Deferred(Box<DeferredLogRead>),
}

impl From<String> for CheckReadGap {
    fn from(reason: String) -> Self {
        Self::Unavailable(reason)
    }
}

/// One failed job's log. A completed job's readable answer is reused from
/// the host's [`log_cache`] for its run attempt. A read that recovered no
/// text, which the log reader reports beside an empty log, is a failed read;
/// when the provider throttled it, the failure carries that typed throttle. `deadline_ms`, when
/// set, bounds every read subprocess by the completion's absolute deadline.
pub(super) fn job_log<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace: &Path,
    run_id: u64,
    job_id: u64,
    job: &CiCommitJobEvidence,
    deadline_ms: Option<u64>,
) -> Result<String, OrbitError> {
    let mut input = json!({
        "run_id": run_id.to_string(),
        "job_id": job_id.to_string(),
        "workspace_path": workspace.to_string_lossy(),
    });
    if let Some(deadline_ms) = deadline_ms {
        input["deadline_ms"] = json!(deadline_ms);
    }
    let cache_key = JobLogKey::for_completed_job(job, run_id, job_id);
    let data_root = &host.run_settings().data_root;
    let cached = cache_key
        .as_ref()
        .and_then(|key| log_cache::load(data_root, key));
    let reused = cached.is_some();
    let response = match cached {
        Some(answer) => answer,
        None => CiJobLogAnswer::decode_response(
            host.run_private_vcs_operation(operations::CI_JOB_LOG, input)?,
        ),
    };
    if let Some(reason) = response.fallback_error.as_deref() {
        let message = format!("the log read recovered no text: {reason}");
        return Err(match response.read_throttle {
            CiLogReadThrottle::Known(throttle) => {
                OrbitError::PrivateVcs(Box::new(PrivateVcsFailure {
                    operation: operations::CI_JOB_LOG.to_string(),
                    class: PrivateVcsFailureClass::Other,
                    message,
                    read_throttle: Some(throttle),
                }))
            }
            // An unreadable throttle is no wait evidence: the read stays
            // the ordinary failure.
            CiLogReadThrottle::Unreadable(_) | CiLogReadThrottle::Absent => {
                OrbitError::Execution(message)
            }
        });
    }
    let unique_failed_step = job.failed_steps.value().and_then(|steps| {
        let [step] = steps.as_slice() else {
            return None;
        };
        step.text()
            .filter(|step| job.failed_step.text() == Some(step))
    });
    let log = response.bound_log(
        job.name.text(),
        super::jobs::failed_step(job),
        unique_failed_step,
    )?;
    // A completed job's readable answer never changes for its run attempt,
    // so later passes reuse it instead of reading the provider again.
    if let (false, Some(key)) = (reused, cache_key.as_ref()) {
        log_cache::store(data_root, key, &response);
    }
    Ok(log)
}

/// Whether a currently failed workflow job has a readable, attributable log.
/// This only wakes the landing: classification and recovery still run there.
pub(in crate::executor::automation::vcs) fn failed_job_logs_readable<
    H: HostEnvironment + ?Sized,
>(
    host: &H,
    workspace: &Path,
    head: &str,
    failed: &[(Option<String>, String)],
    deadline_ms: u64,
) -> Result<bool, OrbitError> {
    let jobs = super::jobs::commit_jobs(host, workspace, head)?;
    for job in jobs.iter().filter(|job| {
        super::jobs::unsuccessful(job)
            && failed.iter().any(|check| super::jobs::answers(job, check))
    }) {
        if super::jobs::concluded_stopped(job).is_some() {
            return Ok(true);
        }
        let (Some(run_id), Some(job_id)) = (job.run_id.number(), job.job_id.number()) else {
            return Ok(false);
        };
        if job_log(host, workspace, run_id, job_id, job, Some(deadline_ms)).is_ok() {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn prerequisite_log<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace: &Path,
    watched_head: &str,
    job: &CiCommitJobEvidence,
    run_id: u64,
    job_id: u64,
    deadline_ms: Option<u64>,
) -> Result<String, CheckReadGap> {
    job_log(host, workspace, run_id, job_id, job, deadline_ms).map_err(|error| {
        let reason = format!("the log of '{}' could not be read: {error}", job_label(job));
        match error
            .private_vcs_failure()
            .and_then(|failure| failure.read_throttle.clone())
        {
            Some(throttle) => CheckReadGap::Deferred(Box::new(DeferredLogRead {
                reason,
                head: watched_head.to_string(),
                repository: job.repository.text().map(ToOwned::to_owned),
                run_id,
                job_id,
                run_attempt: job.run_attempt.number(),
                throttle,
            })),
            None => CheckReadGap::Unavailable(reason),
        }
    })
}
