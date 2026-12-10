//! Job-bound diagnostic and checkout evidence for current CI failures.

use orbit_tools::github_cli::strip_ansi_sequences;
use orbit_types::workflow::{
    BoundCiDiagnosticUnit, CONCURRENCY_CANCELLATION_FIELD, CiErrorGap, CiErrorOperation,
    CiErrorStage, CiRetryableError, CiStepAttribution, job_concurrency_cancellation,
    job_is_inconclusive_cancellation,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

use super::collect::{
    Bounds, investigation_slots, push_retryable_error, push_typed_retryable_error,
};
use super::log_signature::{StepBinding, step_binding};
use super::partition::run_is_completed;
use super::query::{CiQueries, LogScope};

/// Pre-collected per-run evidence passed into [`investigate`].
pub(super) struct PrecollectedRun<'a> {
    pub(super) cached_view: Option<Value>,
    pub(super) reproduced_jobs: Option<&'a BTreeMap<u64, Value>>,
}

/// The findings for a cancelled run whose expansion has nothing to repair —
/// every job is a cancellation without a failed step or one a concurrency
/// group made — or `None` when at least one job may have failed. Lets
/// collection classify such a run from its view alone, before any
/// investigation budget or log read is spent.
pub(super) fn inconclusive_cancellation_findings(
    failure: &Value,
    view: &Value,
) -> Option<Vec<Value>> {
    let jobs = sorted_failed_jobs(view);
    if jobs.is_empty() {
        return Some(vec![inconclusive_cancellation_finding(failure, None)]);
    }
    jobs.iter().all(job_is_inconclusive_cancellation).then(|| {
        jobs.iter()
            .map(|job| inconclusive_cancellation_finding(failure, Some(job)))
            .collect()
    })
}

/// Record on each cancelled job that still lists a failed step whether a
/// workflow concurrency group cancelled it, from the job's own annotations.
///
/// Concurrency cancels a run for a newer one, so the interrupted step reads as
/// failed and its log is routinely incomplete; only the annotation says that
/// nothing failed. Each read is charged to `reads` up to `max_reads`. A failed
/// or skipped read leaves the job unmarked, so it is investigated exactly as
/// before rather than assumed harmless.
pub(super) fn mark_concurrency_cancellations<Q: CiQueries + ?Sized>(
    queries: &Q,
    view: &mut Value,
    reads: &mut usize,
    max_reads: usize,
    skipped: &mut usize,
) {
    let Some(jobs) = view.get_mut("failed_jobs").and_then(Value::as_array_mut) else {
        return;
    };
    for job in jobs {
        if job.get("conclusion").and_then(Value::as_str) != Some("cancelled")
            || job_is_inconclusive_cancellation(job)
        {
            continue;
        }
        let Some(job_id) = job.get("job_id").and_then(Value::as_u64) else {
            continue;
        };
        if *reads >= max_reads {
            *skipped += 1;
            continue;
        }
        *reads += 1;
        match queries.job_concurrency_cancellation(job_id) {
            Ok(Some(annotation)) => job[CONCURRENCY_CANCELLATION_FIELD] = json!(annotation),
            Ok(None) => {}
            Err(error) => {
                job["cancellation_annotations_error"] = json!(
                    orbit_common::security::redaction::redact_all(&error.to_string())
                );
            }
        }
    }
}

/// Stable numeric identity makes a provider's job ordering irrelevant to
/// which findings receive the bounded reads on repeated sweeps.
fn sorted_failed_jobs(view: &Value) -> Vec<Value> {
    let mut jobs = view
        .get("failed_jobs")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    jobs.sort_by_key(|job| job.get("job_id").and_then(Value::as_u64));
    jobs
}

/// Whether a failed job's failing step is an aggregate wait on sibling jobs
/// (the CI gate's `Await ...` step), whose log carries no diagnostic of its own.
fn job_is_aggregate_waiter(job: &Value) -> bool {
    job.get("failed_steps")
        .and_then(Value::as_array)
        .is_some_and(|steps| {
            !steps.is_empty()
                && steps.iter().all(|step| {
                    step.get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|name| {
                            name.trim_start().to_ascii_lowercase().starts_with("await ")
                        })
                })
        })
}

/// Inspect each failed job independently. The row keeps run freshness metadata,
/// but all diagnostic and checkout fields belong only to its named job.
/// `precollected` carries the run's already-fetched view and, when collection
/// evaluated an in-flight descendant hold per job, the reproduced `job_id` map
/// that keeps only those reproduced jobs in `current_failures`.
pub(super) fn investigate<Q: CiQueries + ?Sized>(
    queries: &Q,
    failure: &Value,
    precollected: PrecollectedRun<'_>,
    bounds: &Bounds,
    checkout_log_reads: &mut usize,
    job_log_reads: &mut usize,
    retryable_errors: &mut Vec<Value>,
) -> Vec<Value> {
    let PrecollectedRun {
        cached_view,
        reproduced_jobs,
    } = precollected;
    let Some(run_id) = failure.get("run_id").and_then(Value::as_u64) else {
        push_retryable_error(
            retryable_errors,
            CiErrorStage::Registration,
            CiErrorOperation::RunIdentity,
            None,
            "current failure has no numeric run_id",
        );
        return vec![failure.clone()];
    };
    let view = match cached_view.map_or_else(|| queries.run_view(&run_id.to_string()), Ok) {
        Ok(view) => view,
        Err(error) => {
            push_retryable_error(
                retryable_errors,
                CiErrorStage::Investigation,
                CiErrorOperation::RunView,
                failure.get("run_id"),
                &error.to_string(),
            );
            return vec![failure.clone()];
        }
    };
    let jobs = sorted_failed_jobs(&view);
    if jobs.is_empty() {
        if run_is_completed(failure)
            && failure.get("conclusion").and_then(Value::as_str) == Some("cancelled")
        {
            return vec![inconclusive_cancellation_finding(failure, None)];
        }
        if run_is_completed(failure) {
            push_typed_retryable_error(
                retryable_errors,
                CiRetryableError::new(
                    CiErrorStage::Registration,
                    CiErrorOperation::RunView,
                    "failed run returned no failed jobs",
                )
                .with_run_id(failure.get("run_id"))
                .with_gap(CiErrorGap::NoFailedJobs),
            );
        }
        return vec![failure.clone()];
    }

    let mut findings = Vec::new();
    let mut actionable: Vec<Value> = Vec::new();
    for job in jobs {
        if job_is_inconclusive_cancellation(&job) {
            findings.push(inconclusive_cancellation_finding(failure, Some(&job)));
        } else if reproduced_jobs.is_none_or(|map| {
            job.get("job_id")
                .and_then(Value::as_u64)
                .is_some_and(|id| map.contains_key(&id))
        }) {
            actionable.push(job);
        }
    }
    if actionable.is_empty() {
        return findings;
    }

    // An aggregate waiter's own log only names the sibling that failed; the
    // sibling's log holds the diagnostic. Under a bounded budget the leaf jobs
    // take the reads first, so a waiter is never collected while its leaf is
    // deferred. The sort is stable, keeping `job_id` order within each group.
    actionable.sort_by_key(job_is_aggregate_waiter);
    let leaf_count = actionable
        .iter()
        .filter(|job| !job_is_aggregate_waiter(job))
        .count();
    let remaining_reads = bounds.max_job_log_reads.saturating_sub(*job_log_reads);
    let selected = leaf_first_slots(
        actionable.len(),
        leaf_count,
        remaining_reads,
        bounds.investigation_cursor,
    );
    for (index, job) in actionable.into_iter().enumerate() {
        let mut finding = failure.clone();
        let job_id_value = job.get("job_id").cloned().unwrap_or(Value::Null);
        finding["job_id"] = job_id_value.clone();
        finding["failed_jobs"] = json!([job]);
        if let Some(reproduced_on) = job_id_value
            .as_u64()
            .and_then(|id| reproduced_jobs.and_then(|map| map.get(&id)))
        {
            finding["reproduced_on"] = reproduced_on.clone();
        }
        let mut errors = Vec::new();
        if !selected.contains(&index) {
            push_retryable_error(
                &mut errors,
                CiErrorStage::Investigation,
                CiErrorOperation::JobLogBudget,
                failure.get("run_id"),
                "job evidence was not collected because max_job_log_reads was exhausted",
            );
        } else if let Some(job_id) = finding["job_id"].as_u64() {
            *job_log_reads += 1;
            investigate_job(
                queries,
                &mut finding,
                job_id,
                bounds,
                &view,
                checkout_log_reads,
                &mut errors,
            );
        } else {
            push_retryable_error(
                &mut errors,
                CiErrorStage::Registration,
                CiErrorOperation::JobIdentity,
                failure.get("run_id"),
                "failed job has no numeric job_id",
            );
        }
        for error in &mut errors {
            error["job_id"] = finding["job_id"].clone();
        }
        finding["investigated"] = json!(errors.is_empty());
        finding["evidence_state"] = json!(if errors.is_empty() {
            "complete"
        } else {
            "deferred"
        });
        retryable_errors.extend(errors);
        findings.push(finding);
    }
    findings
}

fn inconclusive_cancellation_finding(failure: &Value, job: Option<&Value>) -> Value {
    let mut finding = failure.clone();
    if let Some(job) = job {
        finding["job_id"] = job.get("job_id").cloned().unwrap_or(Value::Null);
        finding["failed_jobs"] = json!([job]);
    }
    finding["investigated"] = json!(true);
    finding["evidence_state"] = json!("inconclusive");
    finding["inconclusive_reason"] = match job.and_then(job_concurrency_cancellation) {
        Some(annotation) => {
            finding["cancellation_annotation"] = json!(annotation);
            json!("concurrency_cancelled")
        }
        None => json!("cancelled_without_failed_steps"),
    };
    finding
}

fn investigate_job<Q: CiQueries + ?Sized>(
    queries: &Q,
    failure: &mut Value,
    job_id: u64,
    bounds: &Bounds,
    view: &Value,
    checkout_log_reads: &mut usize,
    retryable_errors: &mut Vec<Value>,
) {
    let run_id = failure["run_id"].to_string();
    let mut job_api_log_recovered = false;
    match queries.run_logs(
        &run_id,
        job_id,
        LogScope::Failed,
        bounds.log_max_bytes,
        Some(view),
    ) {
        Ok(log) => {
            if !log_belongs_to_job(&log, job_id) {
                push_retryable_error(
                    retryable_errors,
                    CiErrorStage::Registration,
                    CiErrorOperation::LogJobIdentity,
                    failure.get("run_id"),
                    "log source does not belong to the requested failed job",
                );
                return;
            }
            job_api_log_recovered = log.source == orbit_tools::github_cli::SOURCE_JOB_API_LOG;
            failure["log_job_id"] = json!(job_id);
            let diagnostic = bound_diagnostic(&log, failure, job_id);
            if !log.source_complete || (log.truncated && diagnostic.is_none()) {
                push_retryable_error(
                    retryable_errors,
                    CiErrorStage::Investigation,
                    CiErrorOperation::JobLogTruncated,
                    failure.get("run_id"),
                    "job log source or display is incomplete and no actionable bound diagnostic evidence is available",
                );
            }
            failure["log_source_complete"] = json!(log.source_complete);
            failure["diagnostic_unit"] = diagnostic
                .as_ref()
                .map(BoundCiDiagnosticUnit::to_json)
                .unwrap_or(Value::Null);
            failure["log_excerpt"] = json!(strip_ansi_sequences(&log.text));
            failure["log_truncated"] = json!(log.truncated);
            failure["log_total_bytes"] = json!(log.total_bytes);
            failure["log_returned_bytes"] = json!(log.returned_bytes);
            failure["log_scope"] = json!(LogScope::Failed.as_str());
            failure["log_source"] = json!(log.source);
            failure["log_source_jobs"] = json!(log.source_jobs);
            failure["actual_checkout_shas"] = json!(log.checkout_commits);
            failure["checkout_evidence"] = json!(log.checkout_evidence);
            failure["checkout_evidence_scope"] = json!("failed");
            set_checkout_identity(failure, "failed", &log);
            if log.text.trim().is_empty() {
                push_retryable_error(
                    retryable_errors,
                    CiErrorStage::Investigation,
                    CiErrorOperation::RunLogs,
                    failure.get("run_id"),
                    &with_fallback_cause("query returned no failed-step log text", &log),
                );
            }
        }
        Err(error) => {
            push_retryable_error(
                retryable_errors,
                CiErrorStage::Investigation,
                CiErrorOperation::RunLogs,
                failure.get("run_id"),
                &error.to_string(),
            );
        }
    }

    // Failed-scope evidence remains the source of diagnostic fields. The
    // checkout step normally succeeds and is absent from that log, so fetch
    // all-scope evidence separately only when checkout identity is missing.
    let needs_checkout = failure
        .get("actual_checkout_shas")
        .and_then(Value::as_array)
        .is_none_or(Vec::is_empty)
        || failure
            .get("checkout_evidence_complete")
            .and_then(Value::as_bool)
            != Some(true);
    if !needs_checkout {
        return;
    }
    if job_api_log_recovered {
        failure["checkout_evidence_scope"] = json!("job_api_log");
        if retryable_errors.is_empty() {
            push_retryable_error(
                retryable_errors,
                CiErrorStage::Registration,
                CiErrorOperation::CheckoutEvidence,
                failure.get("run_id"),
                "the complete recovered job log contained no actual checkout SHA; the same job remains eligible for a later sweep",
            );
        }
        return;
    }
    if *checkout_log_reads >= bounds.max_checkout_log_reads {
        failure["checkout_evidence_scope"] = json!("skipped_budget_exhausted");
        push_retryable_error(
            retryable_errors,
            CiErrorStage::Investigation,
            CiErrorOperation::CheckoutEvidenceBudget,
            failure.get("run_id"),
            "actual checkout SHA was not collected because max_checkout_log_reads was exhausted",
        );
        return;
    }
    let run_id = failure["run_id"].to_string();
    // Charge only reads that returned a log. A transient failed request must
    // not consume the sweep's chance to collect checkout evidence elsewhere.
    match queries.run_logs(
        &run_id,
        job_id,
        LogScope::All,
        bounds.log_max_bytes,
        Some(view),
    ) {
        Ok(log) => {
            *checkout_log_reads += 1;
            if !log_belongs_to_job(&log, job_id) {
                push_retryable_error(
                    retryable_errors,
                    CiErrorStage::Registration,
                    CiErrorOperation::CheckoutJobIdentity,
                    failure.get("run_id"),
                    "checkout log source does not belong to the requested failed job",
                );
                return;
            }
            failure["actual_checkout_shas"] = json!(log.checkout_commits);
            failure["checkout_evidence"] = json!(log.checkout_evidence);
            failure["checkout_evidence_scope"] = json!("all");
            set_checkout_identity(failure, "all", &log);
            if !log.checkout_evidence_complete {
                push_retryable_error(
                    retryable_errors,
                    CiErrorStage::Registration,
                    CiErrorOperation::CheckoutEvidence,
                    failure.get("run_id"),
                    "checkout evidence scan reached its hard limit; actual checkout identity is incomplete",
                );
            } else if log.checkout_commits.is_empty() {
                push_retryable_error(
                    retryable_errors,
                    CiErrorStage::Registration,
                    CiErrorOperation::CheckoutEvidence,
                    failure.get("run_id"),
                    &with_fallback_cause("run logs contained no actual checkout SHA", &log),
                );
            }
        }
        Err(error) => {
            failure["checkout_evidence_scope"] = json!("unavailable");
            push_retryable_error(
                retryable_errors,
                CiErrorStage::Investigation,
                CiErrorOperation::RunLogsAll,
                failure.get("run_id"),
                &error.to_string(),
            );
        }
    }
}

/// The primary read is explicitly narrowed with --job. A fallback must name
/// exactly that job; it may never lend another job's checkout or diagnostic.
pub(super) fn log_belongs_to_job(log: &super::query::RunLog, job_id: u64) -> bool {
    if log.source == orbit_tools::github_cli::SOURCE_RUN_LOG {
        return log.source_jobs.is_empty();
    }
    log.source == orbit_tools::github_cli::SOURCE_JOB_API_LOG
        && log.source_jobs.len() == 1
        && log.source_jobs[0].get("job_id").and_then(Value::as_u64) == Some(job_id)
}

/// An evidence gap, extended with the fallback's own outcome when there was
/// one.
///
/// An empty log read is not proof that a run's logs expired: it is also how
/// the `gh run view --log*` blind spot presents, and the per-job fallback runs
/// precisely then. Whichever way the gap arose, the reader is told which query
/// fell short rather than being left to assume retention.
fn with_fallback_cause(gap: &str, log: &super::query::RunLog) -> String {
    match &log.fallback_error {
        Some(reason) => format!("{gap}; the per-job log fallback recovered none either: {reason}"),
        None => gap.to_string(),
    }
}

fn set_checkout_identity(failure: &mut Value, scope: &str, log: &super::query::RunLog) {
    let state = if !log.checkout_evidence_complete {
        "incomplete"
    } else {
        match log.checkout_commits.len() {
            0 => "missing",
            1 => "observed",
            _ => "ambiguous",
        }
    };
    failure["checkout_evidence_complete"] = json!(log.checkout_evidence_complete);
    failure["checkout_evidence_scanned_bytes"] = json!(log.checkout_evidence_scanned_bytes);
    failure["checkout_evidence_source_truncated"] = json!(log.checkout_evidence_source_truncated);
    failure["checkout_evidence_display_truncated"] = json!(log.checkout_evidence_display_truncated);
    failure["checkout_identity"] = json!({
        "state": state,
        "observed_shas": log.checkout_commits,
        "provenance": {
            "source": "runner_log",
            "job_id": failure.get("job_id"),
            // Which query the runner log was read through, and the job whose
            // own log supplied it when the run-scoped read returned nothing.
            "read_via": log.source,
            "jobs": log.source_jobs,
            "scope": scope,
            "complete": log.checkout_evidence_complete,
            "scanned_bytes": log.checkout_evidence_scanned_bytes,
            "source_truncated": log.checkout_evidence_source_truncated,
            // Display caps (evidence line/commit count, or an unrelated
            // overlong line) reduce what is reported without bearing on
            // whether identity itself was captured; see `complete` for that.
            "display_truncated": log.checkout_evidence_display_truncated,
        },
    });
}

/// A unique runner failure unit can only name a unique failed step. Primary
/// gh output also carries job/step columns; reject conflicting labels rather
/// than borrowing a different step's command. Raw fallback logs have no columns.
///
/// A unit whose every line carries gh's unattributed step label names no step
/// at all, so it cannot conflict with one. The collector already selected the
/// one command that completed with a nonzero exit, and the job's metadata
/// names exactly one failed step, so that command is bound to that step and
/// the unit records `step_attribution: "unattributed"`.
pub(super) fn bound_diagnostic(
    log: &super::query::RunLog,
    failure: &Value,
    job_id: u64,
) -> Option<BoundCiDiagnosticUnit> {
    if !log.source_complete {
        return None;
    }
    if !failure["job_id"].is_null() && failure["job_id"].as_u64() != Some(job_id) {
        return None;
    }
    let jobs = failure["failed_jobs"].as_array()?;
    if jobs.len() != 1 {
        return None;
    }
    let job = jobs.first()?;
    if !job["job_id"].is_null() && job["job_id"].as_u64() != Some(job_id) {
        return None;
    }
    let steps = job["failed_steps"].as_array()?;
    if steps.len() != 1 {
        return None;
    }
    let step = steps[0]["name"]
        .as_str()
        .filter(|name| !name.trim().is_empty())?;
    let mut unit = if let Some(text) = &log.diagnostic {
        let clean = strip_ansi_sequences(text);
        BoundCiDiagnosticUnit::runner_command(job_id, step, clean)?
    } else {
        let regions = log.failure_regions.as_ref()?;
        BoundCiDiagnosticUnit::from_raw_failure_regions(regions, job_id, step)?
    };
    if log.source == orbit_tools::github_cli::SOURCE_RUN_LOG {
        let job_name = job["name"].as_str()?;
        match step_binding(unit.text(), job_name, step) {
            Some(StepBinding::Unattributed) => {
                unit = unit.with_step_attribution(CiStepAttribution::Unattributed);
            }
            Some(StepBinding::Named) => {}
            None => return None,
        }
    }
    Some(unit)
}

/// Read slots for a failed run whose leaf jobs occupy `0..leaf_count` and
/// aggregate waiters `leaf_count..candidates`. Leaf jobs take every read first,
/// rotating strictly among themselves when they outnumber the budget; waiters
/// only share the reads left over once every leaf job is covered.
fn leaf_first_slots(
    candidates: usize,
    leaf_count: usize,
    reads: usize,
    cursor: u64,
) -> std::collections::BTreeSet<usize> {
    if leaf_count == 0 || reads == 0 {
        return pool_slots(candidates, reads, cursor);
    }
    if reads <= leaf_count {
        return pool_slots(leaf_count, reads, cursor);
    }
    let mut slots: std::collections::BTreeSet<usize> = (0..leaf_count).collect();
    slots.extend(
        pool_slots(candidates - leaf_count, reads - leaf_count, cursor)
            .into_iter()
            .map(|index| leaf_count + index),
    );
    slots
}

/// Slots within one pool of equally relevant jobs. Runs reserve a single slot
/// for integration priority, so with one read the jobs must still rotate.
fn pool_slots(pool: usize, reads: usize, cursor: u64) -> std::collections::BTreeSet<usize> {
    if reads == 1 && pool > 0 {
        return std::collections::BTreeSet::from([(cursor % pool as u64) as usize]);
    }
    investigation_slots(pool, reads, cursor)
}
