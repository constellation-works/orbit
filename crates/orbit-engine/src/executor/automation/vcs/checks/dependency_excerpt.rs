//! Repair evidence from the failed jobs an authenticated dependency waiter names.

use orbit_types::workflow::CiRerunRoot;
use std::path::Path;

use super::jobs::{excerpt, failed_step, job_label};
use super::log::job_log;
use super::rerun_request::RerunPlanRequest;
use crate::context::HostEnvironment;
use crate::executor::automation::ci::log_signature::error_signature;
use crate::executor::automation::vcs::operations::{CiCommitJobEvidence, CiJobConclusion};

/// The pull request, head and branches a dependency proof is bound to.
pub(super) struct DependencyProofScope<'a> {
    pub(super) workspace: &'a Path,
    pub(super) pr: &'a str,
    pub(super) head: &'a str,
    pub(super) head_branch: &'a str,
    pub(super) base_branch: &'a str,
    pub(super) accepted_base: &'a str,
}

/// Authenticate a waiter's record using the same complete-set proof as reruns.
/// This is a read-only proof: no rerun is reserved or dispatched. Report
/// bounded reasons and use only provider job identities in those reasons.
pub(super) fn dependency_repair_excerpt<H: HostEnvironment + ?Sized>(
    host: &H,
    scope: DependencyProofScope<'_>,
    jobs: &[CiCommitJobEvidence],
    waiter: &CiCommitJobEvidence,
    deadline_ms: Option<u64>,
) -> Result<String, String> {
    let DependencyProofScope {
        workspace,
        pr,
        head,
        head_branch,
        base_branch,
        accepted_base,
    } = scope;
    const PROOF_UNAVAILABLE: &str = "the complete-set proof is unavailable";
    let run = waiter.run_id.number().ok_or(PROOF_UNAVAILABLE)?;
    let waiter_id = waiter.job_id.number().ok_or(PROOF_UNAVAILABLE)?;
    let mut roots = Vec::new();
    for job in jobs.iter().filter(|job| {
        job.run_id.number() == Some(run)
            && job.job_id.number() != Some(waiter_id)
            && matches!(job.conclusion.value(), Some(CiJobConclusion::Failure))
    }) {
        let id = job
            .job_id
            .number()
            .ok_or("a failed job in the run has no provider job ID")?;
        let text = job_log(host, workspace, run, id, job, deadline_ms).map_err(|_| {
            format!("Orbit could not read the log for failed job {id} in run {run}")
        })?;
        let signature = error_signature(&text, failed_step(job));
        if signature.step_fallback {
            return Err(format!(
                "the log for failed job {id} in run {run} has no emitted diagnostic"
            ));
        }
        roots.push(CiRerunRoot {
            job_id: id,
            check: job_label(job),
            classification: "flaky".into(),
            signature: signature.text,
        });
    }
    if roots.is_empty() {
        return Err("the run listed no other failed jobs to authenticate".into());
    }
    let deadline = deadline_ms
        .or_else(|| {
            crate::executor::automation::vcs::completion_deadline::now_ms()
                .ok()?
                .checked_add(15_000)
        })
        .ok_or("the dependency proof deadline is unavailable")?;
    let request = RerunPlanRequest {
        workspace,
        pr: pr.to_string(),
        head,
        head_branch,
        base_branch,
        accepted_base,
        run_id: run,
        roots: &roots,
        deadline_ms: deadline,
    };
    let answer = host
        .run_private_vcs_operation(
            crate::executor::automation::vcs::operations::CI_RERUN_PLAN,
            request.to_input(),
        )
        .map_err(|_| PROOF_UNAVAILABLE)?;
    let plan = &answer["plan"];
    let records = plan["authentication"]["dependencies"]
        .as_array()
        .ok_or(PROOF_UNAVAILABLE)?;
    let record = records
        .iter()
        .find(|record| record["job_id"].as_u64() == Some(waiter_id))
        .ok_or(PROOF_UNAVAILABLE)?;
    let ids = record["dependency_ids"]
        .as_array()
        .ok_or(PROOF_UNAVAILABLE)?;
    let logs = plan["authentication"]["logs"]
        .as_array()
        .ok_or(PROOF_UNAVAILABLE)?;
    let failed = plan["failed_jobs"].as_array().ok_or(PROOF_UNAVAILABLE)?;
    let mut result = String::new();
    // Share the same 2 KiB budget as a single failed-job excerpt.
    let per_job = 2048usize.checked_div(ids.len()).ok_or(PROOF_UNAVAILABLE)?;
    for id in ids {
        let id = id.as_u64().ok_or(PROOF_UNAVAILABLE)?;
        let job = failed
            .iter()
            .find(|job| job["id"].as_u64() == Some(id))
            .ok_or(PROOF_UNAVAILABLE)?;
        let log = logs
            .iter()
            .find(|log| log["job_id"].as_u64() == Some(id))
            .and_then(|log| log["log"].as_str())
            .ok_or(PROOF_UNAVAILABLE)?;
        let label = format!(
            "{} / {} (run {run}, job {id}):\n",
            waiter.workflow.text().ok_or(PROOF_UNAVAILABLE)?,
            job["name"].as_str().ok_or(PROOF_UNAVAILABLE)?
        );
        if label.len() >= per_job {
            return Err("the authenticated dependency labels exceed the excerpt limit".into());
        }
        let mut part = format!("{label}{}\n", excerpt(log));
        if part.len() > per_job {
            let mut end = per_job;
            while !part.is_char_boundary(end) {
                end -= 1;
            }
            part.truncate(end);
        }
        result.push_str(&part);
    }
    Ok(result)
}
