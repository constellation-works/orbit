//! Evidence completeness: which findings may be filed now and which stay
//! deferred, plus the audit and retryable-error shapes filing reports.

use orbit_common::OrbitError;
use orbit_engine::ci_run_event::is_branch_event;
use orbit_tools::github_cli::strip_ansi_sequences;
use orbit_types::workflow::{
    BoundCiDiagnosticUnit, CiErrorOperation, CiErrorStage, CiEvidenceError, CiEvidenceSnapshot,
    CiFailureRow, CiRetryableError, CiSupersedingRun,
};
use serde::{Serialize, Serializer};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

use super::fields::{run_order, text};
use super::log_signature::error_signature;
use crate::app::task::CiSweepFilingEvidence;
use crate::unit::sweep_filing::bounded_error;

/// The reason a current failure with no complete investigation carries.
pub(super) const NOT_INVESTIGATED_MESSAGE: &str =
    "a current CI failure has no complete investigation and cannot be filed safely";

/// The reason an investigated failure with valid binding and no concrete
/// diagnostic carries.
pub(super) const NO_CONCRETE_DIAGNOSTIC_MESSAGE: &str =
    "selected evidence contains no concrete diagnostic";

/// A failure row prepared for the filing pipeline.
#[derive(Debug, Clone)]
pub(super) struct CapturedFailure {
    pub(super) row: CiFailureRow,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum DeferralKind {
    Investigation,
    BranchOwner,
    UnmatchedRun,
}

/// A finding held by filing, with a projection for the sweep report.
#[derive(Debug, Clone)]
pub(super) struct DeferredFailure {
    pub(super) row: CiFailureRow,
    pub(super) reasons: Vec<CiRetryableError>,
    pub(super) kind: DeferralKind,
}

impl Serialize for DeferredFailure {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let row = &self.row;
        let run = &row.run;
        let mut entry = match self.kind {
            DeferralKind::Investigation => json!({
                "job_id": row.job_id,
                "failed_jobs": row.failed_jobs,
                "run_id": run.run_id,
                "url": run.url,
                "workflow": run.workflow,
                "head_branch": run.head_branch,
                "ref_kind": run.ref_kind,
                "investigated": run.investigated == Some(true),
                "retryable": true,
            }),
            DeferralKind::BranchOwner => json!({
                "run_id": run.run_id,
                "job_id": row.job_id,
                "head_branch": run.head_branch,
                "retryable": true,
            }),
            DeferralKind::UnmatchedRun => json!({
                "run_id": run.run_id,
                "url": run.url,
                "workflow": run.workflow,
                "head_branch": run.head_branch,
                "ref_kind": run.ref_kind,
                "investigated": false,
                "retryable": true,
            }),
        };
        entry["reasons"] = json!(self.reasons);
        entry.serialize(serializer)
    }
}

#[derive(Serialize)]
#[serde(untagged)]
pub(super) enum PendingSupersession {
    Collected(Box<orbit_types::workflow::CiPendingFailure>),
    LandedRepair(Value),
}

#[derive(Serialize)]
#[serde(untagged)]
enum GreenRun<'a> {
    Latest(&'a CiFailureRow),
    Superseding(&'a CiSupersedingRun),
}

/// The run a finding is about, as a comparable key across legacy ID spellings.
pub(super) fn run_id_key(entry: &CiFailureRow) -> Option<String> {
    let id = entry.run.run_id.display();
    (!id.is_empty()).then_some(id)
}

/// The corresponding key for a retryable error or generated report entry.
pub(super) fn run_id_value_key(run_id: Option<&Value>) -> Option<String> {
    match run_id {
        Some(Value::Number(number)) => Some(number.to_string()),
        Some(Value::String(text)) if !text.trim().is_empty() => Some(text.trim().to_string()),
        _ => None,
    }
}

/// Split retryable errors by blast radius.
///
/// A job error affects only that job; a run error affects all its jobs. An
/// error that names none — a repository read, a run listing, a pull-request
/// listing — leaves the whole snapshot in doubt: any finding it did produce
/// could be missing the newer run that would have superseded it, so filing
/// from that snapshot is not safe.
pub(super) fn partition_retryable_errors(
    errors: &[CiRetryableError],
) -> (usize, BTreeMap<String, Vec<CiRetryableError>>) {
    let mut snapshot_wide = 0usize;
    let mut by_run: BTreeMap<String, Vec<CiRetryableError>> = BTreeMap::new();
    for error in errors {
        match run_id_value_key(error.run_id.as_ref()) {
            Some(run_id) => by_run.entry(run_id).or_default().push(error.clone()),
            None => snapshot_wide += 1,
        }
    }
    (snapshot_wide, by_run)
}

/// Separate the failures that can be filed from the ones whose evidence is
/// incomplete.
///
/// Per-finding evidence requirements are unchanged: a failure is filed only
/// when collection investigated it fully and no applicable job or run error
/// is recorded. What changes is that a deferred failure now says so in its own entry
/// instead of silently withholding its neighbours.
pub(super) fn split_deferred_failures(
    failures: &[CapturedFailure],
    run_errors: &BTreeMap<String, Vec<CiRetryableError>>,
    schema_version: u64,
) -> (Vec<CapturedFailure>, Vec<DeferredFailure>) {
    let mut complete = Vec::new();
    let mut deferred = Vec::new();
    for failure in failures {
        let row = &failure.row;
        let mut reasons = run_id_key(row)
            .and_then(|run_id| run_errors.get(&run_id))
            .into_iter()
            .flatten()
            .filter(|error| {
                error.job_id.as_ref().is_none_or(Value::is_null)
                    || error.job_id.as_ref() == Some(&row.job_id.to_json())
            })
            .cloned()
            .collect::<Vec<_>>();
        if reasons.is_empty()
            && row.run.investigated == Some(true)
            && let Some(message) = job_evidence_gap(failure, schema_version)
        {
            reasons.push(
                CiRetryableError::new(
                    CiErrorStage::Registration,
                    CiErrorOperation::JobEvidenceIdentity,
                    message,
                )
                .with_run_id(Some(&row.run.run_id.to_json()))
                .with_job_id(Some(&row.job_id.to_json())),
            );
        }
        let investigated = row.run.investigated == Some(true);
        if reasons.is_empty() && investigated {
            complete.push(failure.clone());
            continue;
        }
        if reasons.is_empty() {
            reasons.push(
                CiRetryableError::new(
                    CiErrorStage::Registration,
                    CiErrorOperation::CurrentFailureNotInvestigated,
                    NOT_INVESTIGATED_MESSAGE,
                )
                .with_run_id(Some(&row.run.run_id.to_json())),
            );
        }
        deferred.push(DeferredFailure {
            row: row.clone(),
            reasons,
            kind: DeferralKind::Investigation,
        });
    }
    (complete, deferred)
}

/// A newer green branch-event run (push, schedule or dispatch) of the same
/// workflow on the same branch is stronger evidence than an older red finding.
/// The collector normally moves that red run to `stale_or_superseded`; retaining
/// this check at filing keeps a replayed or hand-constructed snapshot from
/// filing a repair after the branch is already green.
pub(super) fn exclude_already_repaired(
    failures: Vec<CapturedFailure>,
    evidence: &CiEvidenceSnapshot,
) -> (Vec<CapturedFailure>, Vec<Value>) {
    let mut remaining = Vec::new();
    let mut repaired = Vec::new();
    for failure in failures {
        let Some(green) = newer_green_branch_run(&failure.row, evidence) else {
            remaining.push(failure);
            continue;
        };
        repaired.push(json!({
            "run_id": failure.row.run.run_id,
            "workflow": failure.row.run.workflow,
            "head_branch": failure.row.run.head_branch,
            "reason": "newer_push_run_green",
            "superseded_by": green,
        }));
    }
    let mut repaired_ids = repaired
        .iter()
        .filter_map(|entry| run_id_value_key(entry.get("run_id")))
        .collect::<BTreeSet<_>>();
    for stale in evidence.stale_or_superseded.as_deref().unwrap_or_default() {
        if repaired_ids.contains(&run_id_key(stale).unwrap_or_default()) {
            continue;
        }
        let Some(green) = newer_green_branch_run(stale, evidence) else {
            continue;
        };
        repaired.push(json!({
            "run_id": stale.run.run_id,
            "workflow": stale.run.workflow,
            "head_branch": stale.run.head_branch,
            "reason": "newer_push_run_green",
            "superseded_by": green,
        }));
        if let Some(run_id) = run_id_key(stale) {
            repaired_ids.insert(run_id);
        }
    }
    (remaining, repaired)
}

fn newer_green_branch_run<'a>(
    failure: &CiFailureRow,
    evidence: &'a CiEvidenceSnapshot,
) -> Option<GreenRun<'a>> {
    let workflow = text(failure.run.workflow.as_deref());
    let branch = text(failure.run.head_branch.as_deref());
    let failure_order = run_order(&failure.run);
    evidence
        .latest_runs
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter(|row| {
            let run = &row.run;
            text(run.workflow.as_deref()) == workflow
                && text(run.head_branch.as_deref()) == branch
                && is_branch_event(text(run.event.as_deref()))
                && run_order(run) > failure_order
                && run_is_completed_success(run.status.as_deref(), run.conclusion.as_deref())
        })
        .max_by_key(|row| run_order(&row.run))
        .map(GreenRun::Latest)
        .or_else(|| superseding_green_run(failure, evidence).map(GreenRun::Superseding))
}

fn superseding_green_run<'a>(
    failure: &CiFailureRow,
    evidence: &'a CiEvidenceSnapshot,
) -> Option<&'a CiSupersedingRun> {
    evidence
        .stale_or_superseded
        .as_deref()?
        .iter()
        .find_map(|entry| {
            if run_id_key(entry) != run_id_key(failure)
                || text(entry.run.workflow.as_deref()) != text(failure.run.workflow.as_deref())
                || text(entry.run.head_branch.as_deref())
                    != text(failure.run.head_branch.as_deref())
            {
                return None;
            }
            let newer = entry.superseded_by.as_ref()?;
            (is_branch_event(text(newer.event.as_deref()))
                && run_is_completed_success(newer.status.as_deref(), newer.conclusion.as_deref()))
            .then_some(newer)
        })
}

fn run_is_completed_success(status: Option<&str>, conclusion: Option<&str>) -> bool {
    status == Some("completed") && matches!(conclusion, Some("success" | "neutral" | "skipped"))
}

pub(super) fn repaired_audit(mut audit: Value, already_repaired: &[Value]) -> Value {
    audit["already_repaired_count"] = json!(already_repaired.len());
    audit["already_repaired_run_ids"] = json!(
        already_repaired
            .iter()
            .filter_map(|entry| entry.get("run_id").cloned())
            .collect::<Vec<_>>()
    );
    audit
}

/// Old snapshots did not bind the run log or its checkout scan to the named
/// job. They remain readable audit evidence, but must be recollected before
/// filing; inferring attribution from job order would repeat the original bug.
fn job_evidence_gap(failure: &CapturedFailure, schema_version: u64) -> Option<String> {
    let row = &failure.row;
    if schema_version < 2 {
        return Some(
            "legacy run-scoped evidence has no verified job binding; recollect this run"
                .to_string(),
        );
    }
    let Some(job_id) = row.job_id.as_u64() else {
        return Some("failure has no numeric job identity".to_string());
    };
    let jobs = row.failed_jobs.as_ref();
    let Some(job) = jobs
        .filter(|jobs| jobs.len() == 1)
        .and_then(|jobs| jobs.first())
    else {
        return Some("failure must identify exactly one supplying job".to_string());
    };
    if job.job_id.as_u64() != Some(job_id) || row.log_job_id != Some(job_id) {
        return Some("diagnostic evidence is not bound to the named job".to_string());
    }
    if job
        .failed_steps
        .as_ref()
        .is_none_or(|steps| steps.len() != 1)
    {
        return Some("failed step identity is missing or ambiguous within this job".to_string());
    }
    let selected = selected_diagnostic_unit(failure);
    if row
        .diagnostic_unit
        .as_ref()
        .is_some_and(|unit| unit.decoded().is_failure_regions())
        && selected.is_none()
    {
        return Some(
            "failure regions have invalid completeness, omission accounting or attribution"
                .to_string(),
        );
    }
    if row.log_source_complete == Some(false) {
        return Some("job log source is incomplete".to_string());
    }
    if selected.is_none()
        && (strip_ansi_sequences(text(row.log_excerpt.as_deref()))
            .trim()
            .is_empty()
            || row.log_truncated != Some(false))
    {
        return Some("job diagnostic evidence is missing or truncated".to_string());
    }
    if text(row.log_source.as_deref()) == "job_api_log"
        && row
            .log_source_jobs
            .as_ref()
            .is_none_or(|jobs| jobs.len() != 1 || jobs[0].job_id.as_u64() != Some(job_id))
    {
        return Some("fallback log evidence belongs to a different or unknown job".to_string());
    }
    let identity = row.checkout_identity.as_ref();
    let state = match identity.and_then(|identity| identity.state.as_deref()) {
        Some("observed") => "observed",
        Some("incomplete") => "incomplete",
        Some("missing") => "missing",
        Some("ambiguous") => "ambiguous",
        _ => "unknown",
    };
    let provenance = identity.and_then(|identity| identity.provenance.as_ref());
    let job_id_matches = provenance.and_then(|source| source.job_id.as_u64()) == Some(job_id);
    let provenance_complete = provenance.and_then(|source| source.complete) == Some(true);
    let checkout_sha_count = row.run.actual_checkout_shas.as_ref().map_or(0, Vec::len);
    if !job_id_matches || !provenance_complete || state != "observed" || checkout_sha_count != 1 {
        return Some(format!(
            "checkout identity is not completely observed for this job (state={state}, state_is_observed={}, provenance.complete={provenance_complete}, provenance.job_id_matches={job_id_matches}, checkout_sha_count={checkout_sha_count}, checkout_sha_count_is_one={})",
            state == "observed",
            checkout_sha_count == 1
        ));
    }
    None
}

/// Additive schema-2 evidence. Old snapshots remain conservative when their
/// display was truncated; a complete command or explicitly partial failure
/// regions from a completely scanned command can replace that display.
pub(super) fn selected_diagnostic_unit(
    failure: &CapturedFailure,
) -> Option<&BoundCiDiagnosticUnit> {
    let row = &failure.row;
    let unit = row.diagnostic_unit.as_ref()?.decoded().as_bound()?;
    let job = row.failed_jobs.as_ref()?.first()?;
    let step = job.failed_steps.as_ref()?.first()?.name.as_deref()?;
    let job_id = row.job_id.as_u64()?;
    if !unit.matches_binding(job_id, step) {
        return None;
    }
    if unit.as_failure_regions().is_some() && row.log_source_complete != Some(true) {
        return None;
    }
    Some(unit)
}

/// The selected diagnostic text for a failure row whose bound unit passed
/// binding and source-completeness checks.
pub(super) fn selected_diagnostic(failure: &CapturedFailure) -> Option<&str> {
    selected_diagnostic_unit(failure).map(BoundCiDiagnosticUnit::text)
}

/// Separate investigated failures whose validated `diagnostic_unit` holds no
/// concrete diagnostic (only the step-name fallback). Call only after
/// `split_deferred_failures` has verified job, step, source-completeness,
/// fallback-log binding and checkout-identity checks, and after declared
/// infrastructure matching.
pub(super) fn split_no_diagnostic(
    failures: Vec<CapturedFailure>,
) -> (Vec<CapturedFailure>, Vec<(CiFailureRow, Value)>) {
    let mut remaining = Vec::new();
    let mut no_diagnostic = Vec::new();
    for failure in failures {
        match no_diagnostic_entry(&failure) {
            Some(entry) => no_diagnostic.push((failure.row, entry)),
            None => remaining.push(failure),
        }
    }
    (remaining, no_diagnostic)
}

fn no_diagnostic_entry(failure: &CapturedFailure) -> Option<Value> {
    let unit = selected_diagnostic_unit(failure)?;
    let row = &failure.row;
    let job = row.failed_jobs.as_ref()?.first()?;
    let step = job.failed_steps.as_ref()?.first()?.name.as_deref()?;
    if !error_signature(unit.text(), step).step_fallback {
        return None;
    }
    let diagnostic_unit_kind = if unit.as_failure_regions().is_some() {
        "runner_failure_regions"
    } else {
        "runner_command"
    };
    let step_attribution = unit.step_attribution().map(|attr| attr.as_str());
    let checkout_state = row
        .checkout_identity
        .as_ref()
        .and_then(|identity| identity.state.as_deref());
    let checkout_sha = row
        .run
        .actual_checkout_shas
        .as_deref()
        .and_then(|shas| shas.first())
        .map(String::as_str);
    Some(json!({
        "outcome": "no_diagnostic",
        "reason": NO_CONCRETE_DIAGNOSTIC_MESSAGE,
        "run_id": row.run.run_id,
        "job_id": row.job_id,
        "workflow": row.run.workflow,
        "url": row.run.url,
        "head_branch": row.run.head_branch,
        "ref_kind": row.run.ref_kind,
        "event": row.run.event,
        "job": job.name,
        "step": step,
        "evidence_source": {
            "log_source": row.log_source,
            "log_job_id": row.log_job_id,
            "log_source_complete": row.log_source_complete,
            "log_scope": row.log_scope,
            "log_source_jobs": row.log_source_jobs,
            "diagnostic_unit_kind": diagnostic_unit_kind,
            "step_attribution": step_attribution,
            "checkout_identity_state": checkout_state,
            "checkout_sha": checkout_sha,
        },
    }))
}

pub(super) fn no_diagnostic_audit(mut audit: Value, no_diagnostic: &[Value]) -> Value {
    audit["no_diagnostic"] = json!(no_diagnostic.len());
    audit["no_diagnostic_run_ids"] = json!(
        no_diagnostic
            .iter()
            .filter_map(|entry| entry.get("run_id").filter(|id| !id.is_null()).cloned())
            .collect::<Vec<_>>()
    );
    audit["no_diagnostic_job_ids"] = json!(
        no_diagnostic
            .iter()
            .filter_map(|entry| entry.get("job_id").filter(|id| !id.is_null()).cloned())
            .collect::<Vec<_>>()
    );
    audit
}

/// The deferred entries' reasons, flattened back into the error list shape.
pub(super) fn deferred_errors(deferred: &[DeferredFailure]) -> Vec<&CiRetryableError> {
    deferred
        .iter()
        .flat_map(|entry| entry.reasons.iter())
        .collect()
}

/// [ORB-15517] Whether every deferred gap is run-scoped and has collection
/// history that bounds how long it may be deferred. Most registration gaps
/// (owner lookup, missing investigation, a filing-boundary identity gap) have
/// no such threshold, so deferring them would defer them forever.
///
/// Bounded registration gaps are `run_view` when a failed run has no failed
/// jobs and `checkout_evidence` when collection finds no actual checkout SHA.
/// Collection records them per run; checkout identity gaps also retain their
/// run/job/operation (and landing branch/workflow) history for escalation.
/// They hold findings visibly until evidence is complete or escalated and
/// never authorise filing against a guessed checkout.
/// Every other registration gap, including `job_evidence_identity`'s
/// checkout-identity protections (ambiguous SHAs, a provenance job
/// mismatch), stays fail-closed.
pub(super) fn deferral_is_bounded(deferred: &[DeferredFailure]) -> bool {
    let errors = deferred_errors(deferred);
    !errors.is_empty()
        && errors.iter().all(|error| {
            let bounded_registration =
                error.is_no_failed_jobs() || error.operation == CiErrorOperation::CheckoutEvidence;
            error.names_run() && (error.stage != CiErrorStage::Registration || bounded_registration)
        })
}

/// Make partial registration legible: an operator reading the audit must be
/// able to tell "three findings, three filed" from "three findings filed and
/// eleven still owed".
pub(super) fn deferral_audit(mut audit: Value, deferred: &[DeferredFailure]) -> Value {
    audit["deferred_failures"] = json!(deferred.len());
    audit["deferred_failure_run_ids"] = json!(
        deferred
            .iter()
            .map(|entry| entry.row.run.run_id.to_json())
            .collect::<Vec<_>>()
    );
    audit["retryable_errors"] = json!(deferred_errors(deferred).len());
    audit
}

pub(super) fn audit_summary(evidence: &CiEvidenceSnapshot, failures: &[CapturedFailure]) -> Value {
    let latest_run_ids = evidence
        .latest_runs
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter_map(|row| row.run.run_id.present())
        .collect::<Vec<_>>();
    let current_failure_run_ids = failures
        .iter()
        .filter_map(|failure| failure.row.run.run_id.present())
        .collect::<Vec<_>>();
    let investigated_failure_run_ids = failures
        .iter()
        .filter(|failure| failure.row.run.investigated == Some(true))
        .filter_map(|failure| failure.row.run.run_id.present())
        .collect::<Vec<_>>();
    // Demoted errors do not block filing, but the audit still names them.
    let persistent_errors = evidence
        .persistent_retryable_errors
        .as_deref()
        .unwrap_or_default();
    let skipped_runs = evidence.skipped_runs.as_deref().unwrap_or_default();
    json!({
        "skipped_runs": skipped_runs,
        "latest_runs_discovered": latest_run_ids.len(),
        "latest_run_ids": latest_run_ids,
        "current_failures": current_failure_run_ids.len(),
        "current_failure_run_ids": current_failure_run_ids,
        "investigated_failures": investigated_failure_run_ids.len(),
        "investigated_failure_run_ids": investigated_failure_run_ids,
        "tasks_created": 0,
        "created_task_ids": [],
        "existing_task_skips": 0,
        "existing_task_owners": [],
        "deferred_failures": 0,
        "deferred_failure_run_ids": [],
        "retryable_errors": 0,
        "already_repaired_count": 0,
        "already_repaired_run_ids": [],
        "no_diagnostic": 0,
        "no_diagnostic_run_ids": [],
        "no_diagnostic_job_ids": [],
        "pending_supersession": 0,
        "pending_supersession_run_ids": [],
        "persistent_retryable_errors": persistent_errors.len(),
        "persistent_retryable_error_details": persistent_errors,
    })
}

/// Count every failure held back for a possible repair, with its run ids:
/// collection's in-flight-descendant holds and filing's landed-repair holds.
pub(super) fn pending_audit(mut audit: Value, pending: &[PendingSupersession]) -> Value {
    let mut run_ids = Vec::new();
    for entry in pending {
        match entry {
            PendingSupersession::Collected(row) => {
                if let Some(ids) = &row.run_ids {
                    run_ids.extend(ids.iter().map(|id| id.to_json()));
                } else {
                    run_ids.extend(row.run.run_id.present().map(|id| id.to_json()));
                }
            }
            PendingSupersession::LandedRepair(entry) => {
                if let Some(ids) = entry["run_ids"].as_array() {
                    run_ids.extend(ids.iter().cloned());
                }
            }
        }
    }
    audit["pending_supersession"] = json!(pending.len());
    audit["pending_supersession_run_ids"] = json!(run_ids);
    audit
}

pub(super) fn filing_audit(
    mut audit: Value,
    filed: &[CiSweepFilingEvidence],
    skipped_existing: &[Value],
) -> Value {
    let created_task_ids = filed.iter().map(|entry| &entry.task_id).collect::<Vec<_>>();
    let existing_task_owners = skipped_existing
        .iter()
        .filter_map(|entry| entry.get("task_id").cloned())
        .collect::<Vec<_>>();
    audit["tasks_created"] = json!(created_task_ids.len());
    audit["created_task_ids"] = json!(created_task_ids);
    audit["existing_task_skips"] = json!(skipped_existing.len());
    audit["existing_task_owners"] = json!(existing_task_owners);
    audit
}

pub(super) fn retryable_pipeline_error(
    stage: &str,
    audit: &Value,
    errors: Vec<Value>,
) -> OrbitError {
    let mut audit = audit.clone();
    audit["retryable_errors"] = json!(errors.len());
    OrbitError::Execution(format!(
        "ci_failure_sweep retryable: {}",
        json!({
            "outcome": "retryable_error",
            "stage": stage,
            "audit": audit,
            "errors": errors,
        })
    ))
}

/// The one error entry a single failed lookup contributes to
/// `retryable_pipeline_error`. `extra` holds that site's identifying keys and
/// is emitted between `operation` and `retryable`.
pub(super) fn single_retryable_error(
    stage: &str,
    operation: &str,
    extra: Value,
    message: &str,
) -> Value {
    let mut error = Map::from_iter([
        ("stage".to_string(), json!(stage)),
        ("operation".to_string(), json!(operation)),
    ]);
    if let Value::Object(extra) = extra {
        error.extend(extra);
    }
    error.insert("retryable".to_string(), json!(true));
    error.insert("message".to_string(), json!(message));
    Value::Object(error)
}

/// Normalize collected and legacy query gaps at filing intake.
pub(super) fn normalize_retryable_error(fields: &CiEvidenceError) -> CiRetryableError {
    let message = if fields.message.is_missing() {
        fields.error.as_ref().and_then(Value::as_str)
    } else {
        fields.message.as_deref()
    };
    let operation = if fields.operation.is_missing() {
        fields
            .query
            .as_ref()
            .and_then(Value::as_str)
            .map(CiErrorOperation::from)
    } else {
        fields.operation.as_ref().cloned()
    };
    let mut parsed = CiRetryableError::new(
        fields
            .stage
            .as_ref()
            .cloned()
            .unwrap_or(CiErrorStage::Collection),
        operation.unwrap_or(CiErrorOperation::Unknown),
        bounded_error(message.unwrap_or("CI handoff operation failed")),
    )
    .with_run_id(fields.run_id.as_ref())
    .with_job_id(fields.job_id.as_ref());
    if let Some(gap) = fields.gap.as_ref() {
        parsed = parsed.with_gap(gap.clone());
    }
    parsed
}
