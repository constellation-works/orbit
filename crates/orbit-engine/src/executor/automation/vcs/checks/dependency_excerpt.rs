//! Repair evidence from every failed job in an authenticated dependency waiter's run.

use orbit_types::workflow::CiRerunRoot;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use super::failure::CheckFailureClass;
use super::jobs::{commit_jobs, concluded_stopped, conclusion_signature, failed_step, job_label};
use super::log::job_log;
use super::rerun_request::RerunPlanRequest;
use crate::context::HostEnvironment;
use crate::executor::automation::ci::log_signature::{diagnostic_excerpt, error_signature};
use crate::executor::automation::vcs::completion_deadline;
use crate::executor::automation::vcs::operations::{
    CI_RERUN_PLAN, CiCommitJobEvidence, CiJobConclusion, CiJobObservation, CiJobStatus,
};
use crate::executor::automation::vcs::remote_probe::fixed_wait;

/// Shared per-check log excerpt budget (matches [`super::jobs::excerpt`]).
const MAX_EXCERPT_BYTES: usize = 2 * 1024;

const PROOF_UNAVAILABLE: &str = "the complete-set proof is unavailable";

const SIBLING_POLL_BACKOFF_MS: [u64; 3] = [5_000, 10_000, 15_000];

/// The pull request, head and branches a dependency proof is bound to.
pub(super) struct DependencyProofScope<'a> {
    pub(super) workspace: &'a Path,
    pub(super) pr: &'a str,
    pub(super) head: &'a str,
    pub(super) head_branch: &'a str,
    pub(super) base_branch: &'a str,
    pub(super) accepted_base: &'a str,
}

struct RunIdentity<'a> {
    run_id: u64,
    waiter_id: u64,
    run_attempt: Option<u64>,
    head: &'a str,
}

struct AuthenticatedRoot<'a> {
    id: u64,
    name: &'a str,
    step: &'a str,
    signature: &'a str,
    log: Option<&'a str>,
}

/// Authenticate a waiter's record using the same complete-set proof as reruns,
/// after taking a fresh job listing of the waiter's run within `deadline_ms`.
/// This is a read-only proof: no rerun is reserved or dispatched. Report
/// bounded reasons and use only provider job identities in those reasons.
pub(super) fn dependency_repair_excerpt<H: HostEnvironment + ?Sized>(
    host: &H,
    scope: DependencyProofScope<'_>,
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
    let run = waiter.run_id.number().ok_or(PROOF_UNAVAILABLE)?;
    let waiter_id = waiter.job_id.number().ok_or(PROOF_UNAVAILABLE)?;
    if waiter.head_sha.text().is_some_and(|sha| sha != head) {
        return Err(PROOF_UNAVAILABLE.into());
    }
    let identity = RunIdentity {
        run_id: run,
        waiter_id,
        run_attempt: waiter.run_attempt.number(),
        head,
    };
    let fresh_jobs = fresh_completed_run_jobs(host, workspace, &identity, deadline_ms)?;
    let mut roots = Vec::new();
    let mut local_steps = BTreeMap::new();
    let mut unreadable = Vec::new();
    for job in fresh_jobs
        .iter()
        .filter(|job| same_run_sibling(job, &identity))
    {
        if let Some(conclusion) = concluded_stopped(job) {
            let id = job
                .job_id
                .number()
                .ok_or("a failed job in the run has no provider job ID")?;
            local_steps.insert(id, failed_step(job).to_string());
            roots.push(CiRerunRoot {
                job_id: id,
                check: job_label(job),
                classification: CheckFailureClass::Transient.as_str().into(),
                signature: conclusion_signature(conclusion),
            });
            continue;
        }
        if !matches!(job.conclusion.value(), Some(CiJobConclusion::Failure)) {
            continue;
        }
        let id = job
            .job_id
            .number()
            .ok_or("a failed job in the run has no provider job ID")?;
        let step = failed_step(job);
        let text = match job_log(host, workspace, run, id, job, deadline_ms) {
            Ok(text) => text,
            Err(_) => {
                unreadable.push(format!(
                    "failed job {id} in run {run} ('{}', step `{step}`: log unreadable)",
                    job_label(job)
                ));
                continue;
            }
        };
        let signature = error_signature(&text, step);
        if signature.step_fallback {
            return Err(format!(
                "the log for failed job {id} in run {run} has no emitted diagnostic"
            ));
        }
        local_steps.insert(id, step.to_string());
        roots.push(CiRerunRoot {
            job_id: id,
            check: job_label(job),
            classification: "flaky".into(),
            signature: signature.text,
        });
    }
    if !unreadable.is_empty() {
        const MAX_UNREADABLE_NAMES: usize = 8;
        let listed = unreadable
            .iter()
            .take(MAX_UNREADABLE_NAMES)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        let suffix = if unreadable.len() > MAX_UNREADABLE_NAMES {
            format!(
                ", and {} more unreadable jobs",
                unreadable.len() - MAX_UNREADABLE_NAMES
            )
        } else {
            String::new()
        };
        return Err(format!("Orbit could not read the log for {listed}{suffix}"));
    }
    if roots.is_empty() {
        return Err("the run listed no other failed jobs to authenticate".into());
    }
    let deadline = deadline_ms
        .or_else(|| completion_deadline::now_ms().ok()?.checked_add(15_000))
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
        .run_private_vcs_operation(CI_RERUN_PLAN, request.to_input())
        .map_err(|_| PROOF_UNAVAILABLE)?;
    let plan = &answer["plan"];
    if plan["run_id"].as_u64() != Some(run)
        || plan["head_sha"].as_str() != Some(head)
        || identity
            .run_attempt
            .is_some_and(|attempt| plan["run_attempt"].as_u64() != Some(attempt))
    {
        return Err(PROOF_UNAVAILABLE.into());
    }
    let records = plan["authentication"]["dependencies"]
        .as_array()
        .ok_or(PROOF_UNAVAILABLE)?;
    let record = records
        .iter()
        .find(|record| record["job_id"].as_u64() == Some(waiter_id))
        .ok_or(PROOF_UNAVAILABLE)?;
    let waiter_dep_ids: Vec<u64> = record["dependency_ids"]
        .as_array()
        .ok_or(PROOF_UNAVAILABLE)?
        .iter()
        .map(|id| id.as_u64().ok_or(PROOF_UNAVAILABLE))
        .collect::<Result<Vec<_>, _>>()?;
    if waiter_dep_ids.is_empty() {
        return Err(PROOF_UNAVAILABLE.into());
    }
    let waiter_job_ids: BTreeSet<u64> = records
        .iter()
        .filter_map(|entry| entry["job_id"].as_u64())
        .collect();
    let logs = plan["authentication"]["logs"]
        .as_array()
        .ok_or(PROOF_UNAVAILABLE)?;
    let failed = plan["failed_jobs"].as_array().ok_or(PROOF_UNAVAILABLE)?;
    let workflow = waiter.workflow.text().ok_or(PROOF_UNAVAILABLE)?;
    let mut seen = BTreeSet::new();
    let mut ordered_ids = Vec::new();
    for id in waiter_dep_ids
        .into_iter()
        .chain(roots.iter().map(|root| root.job_id))
    {
        if id != waiter_id && !waiter_job_ids.contains(&id) && seen.insert(id) {
            ordered_ids.push(id);
        }
    }
    if ordered_ids.is_empty() {
        return Err(PROOF_UNAVAILABLE.into());
    }
    let mut entries = Vec::with_capacity(ordered_ids.len());
    for id in ordered_ids {
        let job = failed
            .iter()
            .find(|job| job["id"].as_u64() == Some(id))
            .ok_or(PROOF_UNAVAILABLE)?;
        if job["run_id"].as_u64() != Some(run)
            || job["head_sha"].as_str() != Some(head)
            || identity
                .run_attempt
                .is_some_and(|attempt| job["run_attempt"].as_u64() != Some(attempt))
        {
            return Err(PROOF_UNAVAILABLE.into());
        }
        let name = job["name"].as_str().ok_or(PROOF_UNAVAILABLE)?;
        let root = roots
            .iter()
            .find(|root| root.job_id == id)
            .ok_or(PROOF_UNAVAILABLE)?;
        let log_entry = logs
            .iter()
            .find(|log| log["job_id"].as_u64() == Some(id))
            .ok_or(PROOF_UNAVAILABLE)?;
        let log = match log_entry["log"].as_str() {
            Some(log) => Some(log),
            None if log_entry["authenticated"].as_str() == Some("conclusion") => None,
            None => return Err(PROOF_UNAVAILABLE.into()),
        };
        let fallback_step = local_steps.get(&id).map(String::as_str).unwrap_or(name);
        let step = plan_failed_step(job, fallback_step);
        entries.push(AuthenticatedRoot {
            id,
            name,
            step,
            signature: &root.signature,
            log,
        });
    }
    format_authenticated_excerpt(workflow, run, &entries)
}

/// Take a fresh job listing for `identity.head`, waiting within `deadline_ms`
/// until every sibling in the waiter's `(run_id, run_attempt, head)` completes.
fn fresh_completed_run_jobs<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace: &Path,
    identity: &RunIdentity<'_>,
    deadline_ms: Option<u64>,
) -> Result<Vec<CiCommitJobEvidence>, String> {
    let run = identity.run_id;
    let mut fresh_jobs = commit_jobs(host, workspace, identity.head)
        .map_err(|_| format!("the fresh job listing for run {run} could not be read"))?;
    let mut poll = 0usize;
    loop {
        let pending: Vec<&CiCommitJobEvidence> = fresh_jobs
            .iter()
            .filter(|job| same_run_sibling(job, identity) && is_pending(job))
            .collect();
        if pending.is_empty() {
            return Ok(fresh_jobs);
        }
        let Some(deadline) = deadline_ms else {
            return Err(incomplete_inventory_reason(run, &pending));
        };
        let now = completion_deadline::now_ms()
            .map_err(|_| "the dependency proof deadline is unavailable".to_string())?;
        let Some(remaining) = deadline.checked_sub(now).filter(|ms| *ms > 0) else {
            return Err(incomplete_inventory_reason(run, &pending));
        };
        let backoff = SIBLING_POLL_BACKOFF_MS[poll.min(SIBLING_POLL_BACKOFF_MS.len() - 1)];
        poll = poll.saturating_add(1);
        fixed_wait(Duration::from_millis(remaining.min(backoff)));
        fresh_jobs = commit_jobs(host, workspace, identity.head)
            .map_err(|_| format!("the fresh job listing for run {run} could not be read"))?;
    }
}

/// Whether `job` is a sibling in the exact same run, run attempt and head as
/// the waiter, excluding the waiter itself.
fn same_run_sibling(job: &CiCommitJobEvidence, identity: &RunIdentity<'_>) -> bool {
    if job.run_id.number() != Some(identity.run_id)
        || job.job_id.number() == Some(identity.waiter_id)
        || job.head_sha.text() != Some(identity.head)
    {
        return false;
    }
    match identity.run_attempt {
        Some(attempt) => job.run_attempt.number() == Some(attempt),
        None => matches!(
            job.run_attempt,
            CiJobObservation::Missing | CiJobObservation::Null
        ),
    }
}

fn is_pending(job: &CiCommitJobEvidence) -> bool {
    !matches!(job.status.value(), Some(CiJobStatus::Completed))
}

fn incomplete_inventory_reason(run: u64, pending: &[&CiCommitJobEvidence]) -> String {
    const MAX_PENDING_NAMES: usize = 8;
    let mut listed = Vec::new();
    for job in pending.iter().take(MAX_PENDING_NAMES) {
        let status = match job.status.value() {
            Some(CiJobStatus::Unknown(status)) if !status.is_empty() => status.as_str(),
            _ => "pending",
        };
        let id = job
            .job_id
            .number()
            .map(|id| format!("run {run}, job {id}"))
            .unwrap_or_else(|| format!("run {run}, job unknown"));
        listed.push(format!("'{}' ({id}, pending: {status})", job_label(job)));
    }
    let suffix = if pending.len() > MAX_PENDING_NAMES {
        format!(
            ", and {} more pending jobs",
            pending.len() - MAX_PENDING_NAMES
        )
    } else {
        String::new()
    };
    format!(
        "the run job inventory is incomplete; sibling jobs still pending at deadline: {}{suffix}",
        listed.join(", ")
    )
}

fn plan_failed_step<'a>(job: &'a Value, fallback_step: &'a str) -> &'a str {
    job["steps"]
        .as_array()
        .and_then(|steps| {
            steps
                .iter()
                .find(|step| step["conclusion"].as_str() == Some("failure"))
                .or_else(|| {
                    steps.iter().find(|step| {
                        matches!(step["conclusion"].as_str(), Some("cancelled" | "timed_out"))
                    })
                })
                .and_then(|step| step["name"].as_str())
        })
        .unwrap_or(fallback_step)
}

fn format_authenticated_excerpt(
    workflow: &str,
    run: u64,
    entries: &[AuthenticatedRoot<'_>],
) -> Result<String, String> {
    let per_job = MAX_EXCERPT_BYTES
        .checked_div(entries.len())
        .filter(|limit| *limit > 0)
        .ok_or("the authenticated dependency labels exceed the excerpt limit")?;
    let mut result = String::new();
    for entry in entries {
        let header_with_log = format!(
            "{workflow} / {} (run {run}, job {}) failed in step `{}` with signature `{}`:\n",
            entry.name, entry.id, entry.step, entry.signature
        );
        let header_no_log = format!(
            "{workflow} / {} (run {run}, job {}) failed in step `{}` with signature `{}`\n",
            entry.name, entry.id, entry.step, entry.signature
        );
        let part = match entry.log {
            Some(log) if header_with_log.len() + 1 < per_job => {
                let log_budget = per_job - header_with_log.len() - 1;
                let snippet = diagnostic_excerpt(log, log_budget);
                format!("{header_with_log}{snippet}\n")
            }
            _ if header_no_log.len() <= per_job => header_no_log,
            _ => {
                let prefix = format!(
                    "{workflow} / {} (run {run}, job {}) failed in step `{}` with signature `",
                    entry.name, entry.id, entry.step
                );
                let suffix = "`\n";
                if prefix.len() + suffix.len() + 3 <= per_job {
                    let sig_budget = per_job - prefix.len() - suffix.len() - 3;
                    let sig = truncate_utf8(entry.signature, sig_budget);
                    format!("{prefix}{sig}...{suffix}")
                } else {
                    let minimal = format!(
                        "{workflow} / {} (run {run}, job {})\n",
                        entry.name, entry.id
                    );
                    if minimal.len() <= per_job {
                        minimal
                    } else {
                        return Err(
                            "the authenticated dependency labels exceed the excerpt limit".into(),
                        );
                    }
                }
            }
        };
        result.push_str(&part);
    }
    Ok(result)
}

fn truncate_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}
