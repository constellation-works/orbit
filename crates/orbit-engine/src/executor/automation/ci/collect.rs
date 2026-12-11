//! `collect_ci_evidence` — the host-owned CI discovery stage.
//!
//! Runs before any agent is launched, so the credentials it needs never have
//! to cross into a sandbox. What crosses instead is one bounded, redacted
//! snapshot: failed jobs and steps, log excerpts, the event-reported SHA and
//! the commit the runner actually checked out as separate fields, and the
//! stale/superseding evidence that says which failures are still real.
//!
//! "Still real" is decided per relevant identity: workflow, ref, and observed
//! failed jobs. Runs are listed repository-wide so a newer *relevant* success
//! can suppress an older failure, but a queued or in-progress successor is
//! not that evidence, and an unrelated pull-request run cannot erase a
//! landing-branch failure. Already-failed jobs inside an in-flight workflow
//! are current when their evidence is complete; a pending check is not. A red
//! run whose workflow is still running a push on its branch at a descendant
//! commit is held in `pending_supersession`, unless its previous completed run
//! already failed the same job with the same normalized error signature or it
//! has been held past the window.
//!
//! Losing the agent's ability to ask a follow-up question mid-diagnosis is the
//! accepted cost of that boundary. The compensation is that the snapshot is
//! generous and that every bound it hit is reported in `truncation` — a
//! reader must never have to guess whether "no more failures" meant "none" or
//! "we stopped looking".

use orbit_common::OrbitError;
use orbit_common::security::redaction::redact_all;
use orbit_tools::github_cli;
use orbit_types::workflow::{
    CiErrorOperation, CiErrorStage, CiEvidenceCapability, CiEvidenceError, CiEvidenceRepository,
    CiEvidenceSnapshot, CiEvidenceSummary, CiEvidenceTruncation, CiFailureRow, CiRetryableError,
};
use serde::Deserialize;
use serde_json::Value;

use super::history::{Observed, PERSISTENT_AFTER_SWEEPS, RetryableHistory};
use super::investigate::{
    PrecollectedRun, inconclusive_cancellation_findings, investigate,
    mark_concurrency_cancellations,
};
use super::partition::{
    RunPartition, is_actionable_current_failure, is_landing_failure, partition_runs,
    sort_current_failures, supersede_older_when_cancelled_run_is_actionable,
    superseded_cancellation_entry,
};
use super::pending::{Supersession, hold_for_in_flight_descendants};
use super::query::{CiQueries, RemoteBranchHeads, RunViewMemo};
use super::rate_limit::{ThrottleWatch, rate_limit_record, rate_limited_snapshot};
use super::refs::{RefKind, ScannedRef, derive_refs, evidence_head, probe_branches};
use super::{
    OUTCOME_CAPABILITY_UNAVAILABLE, OUTCOME_CURRENT_FAILURES, OUTCOME_NO_CURRENT_FAILURE,
    OUTCOME_RETRYABLE_ERROR, bounded_u64,
};
use crate::executor::automation::github_host::AuthStatus;

/// Snapshot schema version. Bump when a consumer would misread an older
/// snapshot; `file_ci_failure_tasks` reads this field before anything else.
pub(super) const CI_EVIDENCE_SCHEMA_VERSION: u64 = 2;

/// Cap on the single repository-wide run listing. This is a whole-repository
/// budget, not a per-ref one: it has to be deep enough that the integration
/// head's most recent run is still in the page after the pull-request runs
/// that outnumber it, which is why it is far larger than the per-ref bound it
/// replaced. The ceiling is the largest page the run-list request will ask
/// `gh` for, so the bound reported in `truncation` is the one actually applied
/// and a full page always raises the cap note.
const DEFAULT_MAX_RUNS: u64 = 100;

const MAX_MAX_RUNS: u64 = github_cli::RUN_LIST_MAX_LIMIT;

const DEFAULT_MAX_PULL_REQUESTS: u64 = 10;

const MAX_PULL_REQUESTS: u64 = 50;

const DEFAULT_MAX_INVESTIGATED_RUNS: u64 = 6;

const MAX_INVESTIGATED_RUNS: u64 = 25;

const DEFAULT_LOG_MAX_BYTES: u64 = 16_384;

const MAX_LOG_MAX_BYTES: u64 = 262_144;

/// Cap on full-log reads taken purely to evidence a checkout commit. The
/// failed-step log usually lacks it, and a full log can be tens of megabytes.
const DEFAULT_MAX_CHECKOUT_LOG_READS: u64 = 3;

/// Global cap on diagnostic reads, each bound to one failed job.
const DEFAULT_MAX_JOB_LOG_READS: u64 = 6;

const MAX_MAX_JOB_LOG_READS: u64 = 25;

/// Cap on origin probes for branches no scanned head covers. One probe per
/// distinct branch, and only for branches that actually carry a red run.
const DEFAULT_MAX_RETIRED_REF_PROBES: u64 = 20;

const MAX_RETIRED_REF_PROBES: u64 = 100;

const MAX_RETRYABLE_ERROR_CHARS: usize = 500;

/// Cap on job annotation reads that ask whether a cancelled job with a failed
/// step was cancelled by a workflow concurrency group. A job past the cap is
/// investigated as before.
const MAX_CANCELLATION_ANNOTATION_READS: usize = 12;

/// How long a red run may be held in `pending_supersession` for an in-flight
/// descendant before it is filed anyway. A busy landing branch always has one.
const DEFAULT_PENDING_SUPERSESSION_WINDOW_MINUTES: u64 = 30;

const MAX_PENDING_SUPERSESSION_WINDOW_MINUTES: u64 = 1_440;

pub(super) struct Bounds {
    max_runs: u64,
    pub(super) max_pull_requests: u64,
    max_investigated_runs: usize,
    pub(super) log_max_bytes: usize,
    pub(super) max_checkout_log_reads: usize,
    pub(super) max_job_log_reads: usize,
    pub(super) max_retired_ref_probes: usize,
    /// Which overflow candidate this sweep spends its rotating investigation
    /// slot on. Taken from the collection hour unless the caller pins it.
    pub(super) investigation_cursor: u64,
    pending_supersession_window_minutes: u64,
}

fn bounds_from_input(input: &Value) -> Result<Bounds, OrbitError> {
    // Both listings need at least one entry: the list requests reject a
    // zero limit, and a sweep that errors every time can never report a
    // clean result.
    let max_runs = bounded_u64(input, "max_runs", DEFAULT_MAX_RUNS, MAX_MAX_RUNS)?.max(1);
    let max_pull_requests = bounded_u64(
        input,
        "max_pull_requests",
        DEFAULT_MAX_PULL_REQUESTS,
        MAX_PULL_REQUESTS,
    )?
    .max(1);
    let max_investigated_runs = bounded_u64(
        input,
        "max_investigated_runs",
        DEFAULT_MAX_INVESTIGATED_RUNS,
        MAX_INVESTIGATED_RUNS,
    )? as usize;
    let log_max_bytes = bounded_u64(
        input,
        "log_max_bytes",
        DEFAULT_LOG_MAX_BYTES,
        MAX_LOG_MAX_BYTES,
    )? as usize;
    let max_job_log_reads = bounded_u64(
        input,
        "max_job_log_reads",
        DEFAULT_MAX_JOB_LOG_READS,
        MAX_MAX_JOB_LOG_READS,
    )? as usize;
    let max_checkout_log_reads = bounded_u64(
        input,
        "max_checkout_log_reads",
        DEFAULT_MAX_CHECKOUT_LOG_READS,
        MAX_INVESTIGATED_RUNS,
    )? as usize;
    Ok(Bounds {
        max_runs,
        max_pull_requests,
        max_investigated_runs,
        log_max_bytes,
        max_checkout_log_reads,
        max_job_log_reads,
        max_retired_ref_probes: bounded_u64(
            input,
            "max_retired_ref_probes",
            DEFAULT_MAX_RETIRED_REF_PROBES,
            MAX_RETIRED_REF_PROBES,
        )? as usize,
        investigation_cursor: bounded_u64(
            input,
            "investigation_cursor",
            default_investigation_cursor(),
            u64::MAX,
        )?,
        pending_supersession_window_minutes: bounded_u64(
            input,
            "pending_supersession_window_minutes",
            DEFAULT_PENDING_SUPERSESSION_WINDOW_MINUTES,
            MAX_PENDING_SUPERSESSION_WINDOW_MINUTES,
        )?,
    })
}

/// The sweep runs hourly, so the hour advances the rotating investigation slot
/// exactly once per sweep without any state to persist.
fn default_investigation_cursor() -> u64 {
    chrono::Utc::now().timestamp().max(0) as u64 / 3_600
}

/// Collect one CI evidence snapshot. `history` carries how many consecutive
/// collections each run-scoped retryable error has been seen in, and is
/// updated with this collection's errors.
#[cfg(test)]
pub(super) fn collect<Q: CiQueries + ?Sized>(
    queries: &Q,
    input: &Value,
    history: &mut RetryableHistory,
) -> Result<Value, OrbitError> {
    collect_for_sweep(queries, input, history, "direct-collection")
        .map(|snapshot| serde_json::json!(snapshot))
}

pub(super) fn collect_for_sweep<Q: CiQueries + ?Sized>(
    queries: &Q,
    input: &Value,
    history: &mut RetryableHistory,
    sweep_id: &str,
) -> Result<CiEvidenceSnapshot, OrbitError> {
    collect_at(queries, input, history, sweep_id, chrono::Utc::now())
}

/// [`collect_for_sweep`] as of `now`, the clock the `pending_supersession`
/// window is measured against. When GitHub rate-limits any read, the sweep
/// is [rate limited](super::rate_limit): its partial snapshot is dropped and
/// `history` is left as it was, since the sweep did not observe anything.
pub(super) fn collect_at<Q: CiQueries + ?Sized>(
    queries: &Q,
    input: &Value,
    history: &mut RetryableHistory,
    sweep_id: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<CiEvidenceSnapshot, OrbitError> {
    let auth = queries.auth_status();
    let watch = ThrottleWatch::new(queries);
    let before = history.clone();
    let snapshot = collect_observed(&watch, &auth, input, history, sweep_id, now);
    let Some((throttle, reason)) = watch.throttled() else {
        return snapshot;
    };
    *history = before;
    let now_ms = u64::try_from(now.timestamp_millis()).unwrap_or_default();
    Ok(rate_limited_snapshot(
        CI_EVIDENCE_SCHEMA_VERSION,
        evidence_capability(&auth),
        rate_limit_record(&throttle, &reason, now_ms),
        &now.to_rfc3339(),
    ))
}

fn collect_observed<Q: CiQueries + ?Sized>(
    queries: &Q,
    auth: &AuthStatus,
    input: &Value,
    history: &mut RetryableHistory,
    sweep_id: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<CiEvidenceSnapshot, OrbitError> {
    let bounds = bounds_from_input(input)?;
    if !auth.usable() {
        // Stop here on purpose. Every later field would be an empty list that
        // reads exactly like "nothing is failing", and that conclusion
        // requires queries this host could not run.
        history.observe(Vec::new(), sweep_id);
        history.observe_landing_gaps(&std::collections::BTreeSet::new(), sweep_id);
        return Ok(CiEvidenceSnapshot {
            schema_version: CI_EVIDENCE_SCHEMA_VERSION,
            collected: false,
            outcome_hint: Some(OUTCOME_CAPABILITY_UNAVAILABLE.into()),
            capability: Some(evidence_capability(auth)).into(),
            collected_at: Some(now.to_rfc3339()),
            ..Default::default()
        });
    }

    // One view read per run for the whole sweep: investigation and the
    // base-job observation share it rather than each asking GitHub.
    let memo = RunViewMemo::new(queries);
    let queries = &memo;
    let mut retryable_errors: Vec<CiEvidenceError> = Vec::new();
    let repository = match queries.repo_view().and_then(|value| {
        CiEvidenceRepository::deserialize(value)
            .map_err(|error| OrbitError::Execution(error.to_string()))
    }) {
        Ok(repository) => repository,
        Err(error) => {
            push_retryable_error(
                &mut retryable_errors,
                CiErrorStage::Discovery,
                CiErrorOperation::RepoView,
                None,
                &error.to_string(),
            );
            CiEvidenceRepository::default()
        }
    };
    let default_branch = repository
        .default_branch
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);

    let mut notes: Vec<String> = Vec::new();
    let branch_heads = match queries.remote_branch_heads() {
        Ok(heads) => heads,
        Err(error) => RemoteBranchHeads::from_query_error(error.to_string()),
    };
    let refs = derive_refs(
        queries,
        &branch_heads,
        input,
        default_branch.as_deref(),
        &bounds,
        &mut notes,
        &mut retryable_errors,
    )?;

    // One repository-wide query rather than one per ref: a single list is what
    // lets a newer *relevant* success supersede an older failure without
    // asking the ref it ran on whether it has advanced. Selection itself is
    // scoped to workflow/ref/check identity so an unrelated pull request or
    // an in-flight successor cannot hide a landing-branch failure.
    let runs = match queries.repository_runs(bounds.max_runs) {
        Ok(runs) => runs,
        Err(error) => {
            push_retryable_error(
                &mut retryable_errors,
                CiErrorStage::Discovery,
                CiErrorOperation::RunList,
                None,
                &error.to_string(),
            );
            Vec::new()
        }
    };
    let runs_listed = runs.len();
    if runs_listed as u64 == bounds.max_runs {
        notes.push(format!(
            "repository-wide workflow runs were listed at the cap ({}); a workflow whose latest \
             run is older than the newest {} runs in this repository may be absent entirely",
            bounds.max_runs, bounds.max_runs
        ));
    }
    let probes = probe_branches(queries, &branch_heads, &refs, &runs, &bounds, &mut notes);
    let mut partition = RunPartition::default();
    partition_runs(&refs, &runs, &probes, &mut partition);
    let RunPartition {
        latest,
        skipped,
        current,
        mut stale,
        in_flight,
        mixed_candidates,
        mut deferred,
        cancelled_successors,
        in_flight_successors,
        previous_completed,
    } = partition;
    // Before any investigation slot is spent: a red run whose identity is
    // still running on a descendant commit is not filed this sweep, unless it
    // already reproduced or has been held past the window.
    let held = hold_for_in_flight_descendants(
        queries,
        current,
        &Supersession {
            successors: &in_flight_successors,
            previous_completed: &previous_completed,
            window_minutes: bounds.pending_supersession_window_minutes,
            log_max_bytes: bounds.log_max_bytes,
            now,
        },
        &mut notes,
    );
    let mut current = held.current;
    let mut pending_supersession = held.pending;
    let mut reproduced_jobs = held.reproduced_jobs;

    for failure in &mut deferred {
        failure.run.investigated = Some(false);
        if let Some((operation, message)) = probes
            .unverified
            .get(failure.run.head_branch.as_deref().unwrap_or_default())
        {
            push_retryable_error(
                &mut retryable_errors,
                CiErrorStage::Discovery,
                operation.clone(),
                Some(&failure.run.run_id.to_json()),
                message,
            );
        }
    }

    // A cancelled run is screened by its view and job annotations before any
    // investigation slot or log read is spent. When every job is cancelled
    // without a failed step, or was cancelled by a workflow concurrency group
    // (whose interrupted step reads as failed), the run is superseded when a
    // newer run of its workflow/ref exists and inconclusive otherwise; either
    // way it has nothing to repair, so it must not crowd a real failure out of
    // the budget or fail the sweep over a log it never needed. A cancellation
    // with any other failed step stays a candidate and keeps its view for
    // investigation.
    let mut inspect = Vec::new();
    let mut inconclusive = Vec::new();
    let mut superseded_cancellations = 0usize;
    let mut annotation_reads = 0usize;
    let mut annotation_reads_skipped = 0usize;
    let mut screened_views = held.views;
    let mut seen_run_ids = std::collections::BTreeSet::new();
    for failure in current.iter().chain(mixed_candidates.iter()) {
        let Some(run_id) = failure.run.run_id.as_u64() else {
            // Report invalid identities before applying investigation budgets:
            // dropping the run here would turn missing evidence into a clean sweep.
            push_retryable_error(
                &mut retryable_errors,
                CiErrorStage::Registration,
                CiErrorOperation::RunIdentity,
                None,
                "current failure has no numeric run_id",
            );
            continue;
        };
        if !seen_run_ids.insert(run_id) {
            continue;
        }
        if failure.run.status.as_deref() == Some("completed")
            && failure.run.conclusion.as_deref() == Some("cancelled")
        {
            // A failed screen leaves the run to ordinary investigation, which
            // queries and reports the view itself.
            let view = screened_views
                .remove(&run_id)
                .map_or_else(|| queries.run_view(&run_id.to_string()), Ok);
            if let Ok(mut view) = view {
                mark_concurrency_cancellations(
                    queries,
                    &mut view,
                    &mut annotation_reads,
                    MAX_CANCELLATION_ANNOTATION_READS,
                    &mut annotation_reads_skipped,
                );
                match inconclusive_cancellation_findings(failure, &view) {
                    Some(findings) => {
                        match cancelled_successors.get(&run_id) {
                            Some(newer) => {
                                stale.push(superseded_cancellation_entry(failure, newer));
                                superseded_cancellations += 1;
                            }
                            None => inconclusive.extend(findings),
                        }
                        continue;
                    }
                    None => {
                        screened_views.insert(run_id, view);
                    }
                }
            }
        }
        inspect.push(failure.clone());
    }
    sort_current_failures(&mut inspect);
    let investigation_candidates = inspect.len();
    let selected = investigation_slots(
        investigation_candidates,
        bounds.max_investigated_runs,
        bounds.investigation_cursor,
    );
    let attempted = selected.len();
    if investigation_candidates > attempted {
        notes.push(format!(
            "{} of {investigation_candidates} current or mixed-state runs were listed but not \
             investigated (max_investigated_runs={attempted}); their run URLs are still present, \
             and the rotating slot reaches a different overflow candidate on the next sweep",
            investigation_candidates - attempted
        ));
        for (index, failure) in inspect.iter().enumerate() {
            if selected.contains(&index) {
                continue;
            }
            // An unexpanded in-flight summary carries no `failed_jobs`, so the
            // actionable filter below drops it. Without this error the skipped
            // mixed-state candidate would vanish without a trace.
            let message = if failure.run.status.as_deref() == Some("completed") {
                "current failure was not investigated because max_investigated_runs was exhausted"
            } else {
                "in-flight run was not investigated because max_investigated_runs was exhausted"
            };
            push_retryable_error(
                &mut retryable_errors,
                CiErrorStage::Investigation,
                CiErrorOperation::InvestigationBudget,
                Some(&failure.run.run_id.to_json()),
                message,
            );
        }
    }
    let mut checkout_log_reads = 0usize;
    let mut job_log_reads = 0usize;
    let mut findings = Vec::new();
    for (index, failure) in inspect.iter_mut().enumerate() {
        if !selected.contains(&index) {
            failure.run.investigated = Some(false);
            findings.push(failure.clone());
            continue;
        }
        let run_id = failure.run.run_id.as_u64();
        let cached_view = run_id.and_then(|run_id| screened_views.remove(&run_id));
        let run_reproduced = run_id.and_then(|run_id| reproduced_jobs.remove(&run_id));
        findings.extend(investigate(
            queries,
            failure,
            PrecollectedRun {
                cached_view,
                reproduced_jobs: run_reproduced.as_ref(),
            },
            &bounds,
            &mut checkout_log_reads,
            &mut job_log_reads,
            &mut retryable_errors,
        ));
    }
    let mut remaining = Vec::new();
    for finding in findings {
        if finding.is_inconclusive_cancellation() {
            inconclusive.push(finding);
            continue;
        }
        if is_actionable_current_failure(&finding) {
            remaining.push(finding);
        }
    }
    // A partially reproduced run is held per job before its cancellation
    // annotations are screened. Remove only jobs actually emitted as
    // inconclusive; whole-run holds and unclassified jobs remain pending.
    let inconclusive_jobs: std::collections::BTreeSet<_> = inconclusive
        .iter()
        .filter_map(|finding| Some((finding.run.run_id.as_u64()?, finding.job_id.as_u64()?)))
        .collect();
    pending_supersession.retain(
        |entry| match (entry.run.run_id.as_u64(), entry.job_id.as_u64()) {
            (Some(run_id), Some(job_id)) => !inconclusive_jobs.contains(&(run_id, job_id)),
            _ => true,
        },
    );
    if !pending_supersession.is_empty() {
        notes.push(format!(
            "{} current failure(s) are held in pending_supersession because a newer push run of \
             the same workflow on the same branch is still running at a descendant commit and \
             the failure has not reproduced on a previous completed run; each is filed once it \
             reproduces or after {} minutes",
            pending_supersession.len(),
            bounds.pending_supersession_window_minutes
        ));
    }
    current = supersede_older_when_cancelled_run_is_actionable(remaining, &mut stale);
    let observed = history.observe(retryable_errors, sweep_id);
    let (retryable_errors, persistent_errors) =
        escalate_landing_gaps(&refs, &current, observed, history, sweep_id);
    let (mut current, persistently_incomplete) =
        split_persistently_incomplete(current, &persistent_errors, &retryable_errors);
    let landing_evidence_incomplete =
        landing_evidence_incomplete(&refs, &persistently_incomplete, &persistent_errors);
    sort_current_failures(&mut current);
    sort_current_failures(&mut inconclusive);
    let discovered = current.len();
    let (current, branch_failures): (Vec<_>, Vec<_>) = current
        .into_iter()
        .partition(|failure| is_landing_failure(&refs, failure));
    let investigated_ids = current
        .iter()
        .chain(branch_failures.iter())
        .filter(|failure| failure.run.investigated == Some(true))
        .filter_map(|failure| failure.run.run_id.present().cloned())
        .collect::<Vec<_>>();
    let latest_ids = latest
        .iter()
        .filter_map(|run| run.run.run_id.present().cloned())
        .collect::<Vec<_>>();
    let current_ids = current
        .iter()
        .filter_map(|run| run.run.run_id.present().cloned())
        .collect::<Vec<_>>();
    let pending_ids = pending_supersession
        .iter()
        .filter_map(|entry| entry.run.run_id.present().cloned())
        .collect::<Vec<_>>();
    let deferred_ids = deferred
        .iter()
        .filter_map(|run| run.run.run_id.present().cloned())
        .collect::<Vec<_>>();
    let inconclusive_ids = inconclusive
        .iter()
        .filter_map(|run| run.run.run_id.present().cloned())
        .collect::<Vec<_>>();
    let inconclusive_job_ids = inconclusive
        .iter()
        .filter_map(|run| run.job_id.as_ref().cloned())
        .collect::<Vec<_>>();
    let inconclusive_count = inconclusive.len();
    if inconclusive_count > 0 {
        notes.push(format!(
            "{inconclusive_count} cancelled job(s) had no failed steps or were cancelled by a \
             workflow concurrency group, and were classified inconclusive; cancellation is not \
             a pass, but there is no failed step to repair"
        ));
    }
    if annotation_reads_skipped > 0 {
        notes.push(format!(
            "{annotation_reads_skipped} cancelled job(s) with a failed step were not checked for \
             a concurrency cancellation (cap {MAX_CANCELLATION_ANNOTATION_READS}) and were \
             investigated as failures"
        ));
    }
    if !persistent_errors.is_empty() {
        notes.push(format!(
            "{} retryable error(s) repeated on {} or more consecutive sweeps for the same run, \
             job and operation; they are reported in persistent_retryable_errors and no longer \
             fail the sweep, and {} incomplete finding(s) they held are listed in \
             persistently_incomplete",
            persistent_errors.len(),
            super::history::PERSISTENT_AFTER_SWEEPS,
            persistently_incomplete.len(),
        ));
    }
    if !landing_evidence_incomplete.is_empty() {
        notes.push(format!(
            "{} landing-branch failure(s) stayed unfileable for {PERSISTENT_AFTER_SWEEPS} or more \
             consecutive sweeps; they are listed in landing_evidence_incomplete so filing \
             escalates them to a task instead of deferring them again",
            landing_evidence_incomplete.len(),
        ));
    }
    if superseded_cancellations > 0 {
        notes.push(format!(
            "{superseded_cancellations} cancelled run(s) had no failed steps and a newer run of \
             the same workflow on the same branch; they are listed in stale_or_superseded"
        ));
    }
    let investigated_count = investigated_ids.len();
    let retryable_error_count = retryable_errors.len();
    let unverified_refs = probes.unverified.keys().cloned().collect::<Vec<_>>();

    let summary = CiEvidenceSummary {
        skipped_runs: Some(skipped.len()),
        latest_runs_discovered: Some(latest_ids.len()),
        latest_run_ids: Some(latest_ids),
        current_failures: Some(current_ids.len()),
        current_failure_run_ids: Some(current_ids),
        branch_failures: Some(branch_failures.len()),
        branch_failure_run_ids: Some(
            branch_failures
                .iter()
                .filter_map(|failure| failure.run.run_id.present().cloned())
                .collect::<Vec<_>>(),
        ),
        investigated_failures: Some(investigated_count),
        investigated_failure_run_ids: Some(investigated_ids),
        deferred_failures: Some(deferred_ids.len()),
        deferred_failure_run_ids: Some(deferred_ids),
        pending_supersession: Some(pending_ids.len()),
        pending_supersession_run_ids: Some(pending_ids),
        inconclusive: Some(inconclusive_count),
        inconclusive_run_ids: Some(inconclusive_ids),
        superseded_cancellations: Some(superseded_cancellations),
        inconclusive_job_ids: Some(inconclusive_job_ids),
        retryable_errors: Some(retryable_error_count),
        persistent_retryable_errors: Some(persistent_errors.len()),
        persistently_incomplete_run_ids: Some(
            persistently_incomplete
                .iter()
                .filter_map(|failure| failure.run.run_id.present().cloned())
                .collect::<Vec<_>>(),
        ),
        landing_evidence_incomplete_run_ids: Some(
            landing_evidence_incomplete
                .iter()
                .filter_map(|failure| failure.run.run_id.present().cloned())
                .collect::<Vec<_>>(),
        ),
        ..Default::default()
    };
    let truncation = CiEvidenceTruncation {
        refs_scanned: Some(refs.len()),
        runs_listed: Some(runs_listed),
        max_runs: Some(bounds.max_runs),
        pull_requests_scanned: Some(
            refs.iter()
                .filter(|scanned| scanned.kind == RefKind::PullRequest)
                .count(),
        ),
        max_pull_requests: Some(bounds.max_pull_requests),
        current_failures_discovered: Some(discovered),
        current_failures_investigation_attempted: Some(attempted),
        current_failures_investigated: Some(investigated_count),
        inconclusive: Some(inconclusive_count),
        log_max_bytes: Some(bounds.log_max_bytes),
        job_log_reads: Some(job_log_reads),
        max_job_log_reads: Some(bounds.max_job_log_reads),
        checkout_log_reads: Some(checkout_log_reads),
        max_checkout_log_reads: Some(bounds.max_checkout_log_reads),
        retired_refs: Some(probes.retired.iter().cloned().collect()),
        closed_pull_request_refs: Some(probes.closed.keys().cloned().collect()),
        cancellation_annotation_reads: Some(annotation_reads),
        max_cancellation_annotation_reads: Some(MAX_CANCELLATION_ANNOTATION_READS),
        unverified_refs: Some(unverified_refs),
        max_retired_ref_probes: Some(bounds.max_retired_ref_probes),
        investigation_cursor: Some(bounds.investigation_cursor),
        pending_supersession_window_minutes: Some(bounds.pending_supersession_window_minutes),
        notes: Some(notes),
        ..Default::default()
    };
    let base_job_runs = super::resolution::observe_base_jobs(queries, &refs, &runs);
    let outcome = if retryable_error_count > 0 {
        OUTCOME_RETRYABLE_ERROR
    } else if current.is_empty()
        && branch_failures.is_empty()
        && landing_evidence_incomplete.is_empty()
    {
        OUTCOME_NO_CURRENT_FAILURE
    } else {
        OUTCOME_CURRENT_FAILURES
    };
    Ok(CiEvidenceSnapshot {
        schema_version: CI_EVIDENCE_SCHEMA_VERSION,
        collected: true,
        base_job_runs: base_job_runs.into(),
        outcome_hint: Some(outcome.into()),
        capability: Some(evidence_capability(auth)).into(),
        repository: Some(repository),
        heads: Some(refs.iter().map(evidence_head).collect()),
        latest_runs: Some(latest),
        skipped_runs: Some(skipped),
        current_failures: Some(current),
        branch_failures: Some(branch_failures),
        stale_or_superseded: Some(stale),
        in_flight: Some(in_flight),
        deferred: Some(deferred),
        pending_supersession: Some(pending_supersession),
        inconclusive: Some(inconclusive),
        retryable_errors: Some(retryable_errors),
        persistent_retryable_errors: Some(persistent_errors),
        persistently_incomplete: Some(persistently_incomplete),
        landing_evidence_incomplete: Some(landing_evidence_incomplete),
        summary: Some(summary),
        truncation: Some(truncation),
        collected_at: Some(now.to_rfc3339()),
        ..Default::default()
    })
}

fn evidence_capability(auth: &AuthStatus) -> CiEvidenceCapability {
    CiEvidenceCapability {
        available: Some(auth.available).into(),
        authenticated: Some(auth.authenticated).into(),
        detail: Some(auth.detail.clone()),
        ..Default::default()
    }
}

/// Move each incomplete finding whose evidence gap has become persistent out
/// of the failure list. A finding that still has a retryable error of its own
/// stays, so filing keeps deferring it until that error degrades as well.
fn split_persistently_incomplete(
    findings: Vec<CiFailureRow>,
    persistent: &[CiEvidenceError],
    retryable: &[CiEvidenceError],
) -> (Vec<CiFailureRow>, Vec<CiFailureRow>) {
    if persistent.is_empty() {
        return (findings, Vec::new());
    }
    findings.into_iter().partition(|finding| {
        finding.run.investigated == Some(true)
            || !persistent.iter().any(|error| error_covers(error, finding))
            || retryable.iter().any(|error| error_covers(error, finding))
    })
}

/// Whether a run-scoped error is about this finding: its run, and its job
/// when the error names one.
fn error_covers(error: &CiEvidenceError, finding: &CiFailureRow) -> bool {
    error.run_id.as_ref().filter(|id| !id.is_null()) == Some(&finding.run.run_id.to_json())
        && error
            .job_id
            .as_ref()
            .filter(|id| !id.is_null())
            .is_none_or(|id| *id == finding.job_id.to_json())
}

/// Branch and workflow: what stays red on a landing branch while each push
/// replaces the run it is observed on.
fn landing_identity(finding: &CiFailureRow) -> String {
    format!(
        "{}\n{}",
        finding.run.head_branch.as_deref().unwrap_or_default(),
        finding.run.workflow.as_deref().unwrap_or_default(),
    )
}

/// Retry has to escalate. A landing-branch failure whose evidence gaps are
/// keyed by run never becomes persistent while every push starts a new red
/// run, so it would be deferred, and fail the sweep, indefinitely. Once its
/// branch and workflow have stayed unfileable for
/// [`PERSISTENT_AFTER_SWEEPS`] consecutive sweeps, its gaps are reported as
/// persistent, which moves it to `persistently_incomplete` and on to
/// `landing_evidence_incomplete` for filing to escalate.
fn escalate_landing_gaps(
    refs: &[ScannedRef],
    findings: &[CiFailureRow],
    observed: Observed,
    history: &mut RetryableHistory,
    sweep_id: &str,
) -> (Vec<CiEvidenceError>, Vec<CiEvidenceError>) {
    let Observed {
        mut retryable,
        mut persistent,
    } = observed;
    let unfileable = findings
        .iter()
        .filter(|finding| {
            finding.run.investigated != Some(true)
                && is_landing_failure(refs, finding)
                && retryable
                    .iter()
                    .chain(&persistent)
                    .any(|error| error_covers(error, finding))
        })
        .collect::<Vec<_>>();
    let identities = unfileable
        .iter()
        .map(|finding| landing_identity(finding))
        .collect();
    let streaks = history.observe_landing_gaps(&identities, sweep_id);
    for finding in unfileable {
        let Some(&sweeps) = streaks
            .get(&landing_identity(finding))
            .filter(|sweeps| **sweeps >= PERSISTENT_AFTER_SWEEPS)
        else {
            continue;
        };
        let (escalated, kept): (Vec<_>, Vec<_>) = retryable
            .into_iter()
            .partition(|error| error_covers(error, finding));
        retryable = kept;
        for mut error in escalated {
            error.mark_persistent(sweeps);
            persistent.push(error);
        }
    }
    (retryable, persistent)
}

/// The persistently incomplete findings on a landing branch, each with the
/// gaps that kept it unfileable and for how many sweeps.
fn landing_evidence_incomplete(
    refs: &[ScannedRef],
    persistently_incomplete: &[CiFailureRow],
    persistent: &[CiEvidenceError],
) -> Vec<CiFailureRow> {
    persistently_incomplete
        .iter()
        .filter(|finding| is_landing_failure(refs, finding))
        .map(|finding| {
            let gaps = persistent
                .iter()
                .filter(|error| error_covers(error, finding))
                .cloned()
                .collect::<Vec<_>>();
            let mut entry = finding.clone();
            entry.consecutive_sweeps = Some(
                gaps.iter()
                    .filter_map(|error| error.consecutive_sweeps)
                    .max()
                    .unwrap_or(PERSISTENT_AFTER_SWEEPS),
            );
            entry.evidence_gaps = Some(gaps);
            entry
        })
        .collect()
}

/// Which candidates this sweep spends its investigation budget on.
///
/// The budget is smaller than the candidate list often enough that a fixed
/// prefix would mean the same runs are investigated every hour and everything
/// below the cap is never investigated at all — a permanent starvation that no
/// number of sweeps resolves. So the ranked prefix keeps all but one slot, and
/// the last slot rotates through the remainder: the landing-branch failures
/// that gate delivery still go first, and every other candidate is reached
/// within one rotation instead of never. With a budget of one there is nothing
/// to rotate and the highest-ranked candidate keeps the slot.
pub(super) fn investigation_slots(
    candidates: usize,
    budget: usize,
    cursor: u64,
) -> std::collections::BTreeSet<usize> {
    let attempted = candidates.min(budget);
    let mut slots: std::collections::BTreeSet<usize> = (0..attempted).collect();
    if candidates <= attempted || attempted < 2 {
        return slots;
    }
    let rotating = attempted - 1;
    slots.remove(&rotating);
    let overflow = candidates - rotating;
    slots.insert(rotating + (cursor % overflow as u64) as usize);
    slots
}

/// Record one retryable gap. Every collection entry is built here, so its
/// shape is [`CiRetryableError`]'s.
pub(super) fn push_retryable_error(
    errors: &mut Vec<CiEvidenceError>,
    stage: CiErrorStage,
    operation: CiErrorOperation,
    run_id: Option<&Value>,
    message: &str,
) {
    push_typed_retryable_error(
        errors,
        CiRetryableError::new(stage, operation, message).with_run_id(run_id),
    );
}

/// Record a gap built by the caller, such as one carrying a [`CiErrorGap`],
/// after redacting and bounding its message.
pub(super) fn push_typed_retryable_error(
    errors: &mut Vec<CiEvidenceError>,
    mut error: CiRetryableError,
) {
    let redacted = redact_all(&error.message);
    error.message = redacted.chars().take(MAX_RETRYABLE_ERROR_CHARS).collect();
    errors.push(error.into());
}
