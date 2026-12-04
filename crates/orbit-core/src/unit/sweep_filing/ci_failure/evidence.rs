//! Evidence completeness: which findings may be filed now and which stay
//! deferred, plus the audit and retryable-error shapes filing reports.

use orbit_common::OrbitError;
use orbit_engine::ci_run_event::is_branch_event;
use orbit_tools::github_cli::strip_ansi_sequences;
use orbit_types::workflow::{
    BoundCiDiagnosticUnit, CiErrorGap, CiErrorOperation, CiErrorStage, CiRetryableError,
    DecodedCiDiagnosticUnit,
};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

use super::fields::{run_order, value_string};
use super::log_signature::error_signature;
use crate::unit::sweep_filing::bounded_error;

/// The reason a current failure with no complete investigation carries.
pub(super) const NOT_INVESTIGATED_MESSAGE: &str =
    "a current CI failure has no complete investigation and cannot be filed safely";

/// One captured CI failure row from a sweep snapshot, with its
/// `diagnostic_unit` decoded once at filing intake.
#[derive(Debug, Clone)]
pub(super) struct CapturedFailure {
    pub(super) row: Value,
    pub(super) diagnostic_unit: DecodedCiDiagnosticUnit,
}

impl CapturedFailure {
    /// Decode one snapshot failure row at the filing intake boundary.
    pub(super) fn decode(row: Value) -> Self {
        let diagnostic_unit = BoundCiDiagnosticUnit::decode_snapshot(row.get("diagnostic_unit"));
        Self {
            row,
            diagnostic_unit,
        }
    }
}

/// A failure filing holds back, with the gaps that hold it. `row` is the
/// failure's identifying fields; `reasons` is emitted after them.
#[derive(Debug, Clone)]
pub(super) struct DeferredFailure {
    pub(super) row: Value,
    pub(super) reasons: Vec<CiRetryableError>,
}

impl DeferredFailure {
    fn to_json(&self) -> Value {
        let mut entry = self.row.as_object().cloned().unwrap_or_default();
        entry.insert(
            "reasons".into(),
            Value::Array(self.reasons.iter().map(CiRetryableError::to_json).collect()),
        );
        Value::Object(entry)
    }
}

impl Serialize for DeferredFailure {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_json().serialize(serializer)
    }
}

/// The snapshot entry fields [`normalize_retryable_error`] reads, including
/// the version-1 `query_errors` keys `query` and `error`. Each keeps an
/// explicit `null` apart from an absent key.
#[derive(Default, Deserialize)]
#[serde(default)]
struct SnapshotErrorFields {
    #[serde(deserialize_with = "present")]
    stage: Option<Value>,
    #[serde(deserialize_with = "present")]
    operation: Option<Value>,
    #[serde(deserialize_with = "present")]
    query: Option<Value>,
    #[serde(deserialize_with = "present")]
    run_id: Option<Value>,
    #[serde(deserialize_with = "present")]
    job_id: Option<Value>,
    #[serde(deserialize_with = "present")]
    message: Option<Value>,
    #[serde(deserialize_with = "present")]
    error: Option<Value>,
    #[serde(deserialize_with = "present")]
    gap: Option<Value>,
}

/// The run a snapshot entry — a retryable error or a current failure — is
/// about, as a comparable key. Collection emits a numeric `run_id`; the
/// version-1 `query_errors` shape used a string.
pub(super) fn run_id_key(entry: &Value) -> Option<String> {
    run_id_value_key(entry.get("run_id"))
}

/// [`run_id_key`] for a `run_id` value already read, such as a
/// [`CiRetryableError`]'s.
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
                    || error.job_id.as_ref() == row.get("job_id")
            })
            .cloned()
            .collect::<Vec<_>>();
        if reasons.is_empty()
            && row.get("investigated").and_then(Value::as_bool) == Some(true)
            && let Some(message) = job_evidence_gap(failure, schema_version)
        {
            reasons.push(
                CiRetryableError::new(
                    CiErrorStage::Registration,
                    CiErrorOperation::JobEvidenceIdentity,
                    message,
                )
                .with_run_id(row.get("run_id"))
                .with_job_id(row.get("job_id")),
            );
        }
        let investigated = row.get("investigated").and_then(Value::as_bool) == Some(true);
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
                .with_run_id(row.get("run_id")),
            );
        }
        let deferred_row = json!({
            "job_id": row.get("job_id"),
            "failed_jobs": row.get("failed_jobs"),
            "run_id": row.get("run_id"),
            "url": row.get("url"),
            "workflow": row.get("workflow"),
            "head_branch": row.get("head_branch"),
            "ref_kind": row.get("ref_kind"),
            "investigated": investigated,
            "retryable": true,
        });
        deferred.push(DeferredFailure {
            row: deferred_row,
            reasons,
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
    evidence: &Value,
) -> (Vec<CapturedFailure>, Vec<Value>) {
    let mut remaining = Vec::new();
    let mut repaired = Vec::new();
    for failure in failures {
        let Some(green) = newer_green_branch_run(&failure.row, evidence) else {
            remaining.push(failure);
            continue;
        };
        repaired.push(json!({
            "run_id": failure.row.get("run_id"),
            "workflow": failure.row.get("workflow"),
            "head_branch": failure.row.get("head_branch"),
            "reason": "newer_push_run_green",
            "superseded_by": green,
        }));
    }
    let mut repaired_ids = repaired
        .iter()
        .filter_map(run_id_key)
        .collect::<BTreeSet<_>>();
    for stale in evidence
        .get("stale_or_superseded")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if repaired_ids.contains(&run_id_key(stale).unwrap_or_default()) {
            continue;
        }
        let Some(green) = newer_green_branch_run(stale, evidence) else {
            continue;
        };
        repaired.push(json!({
            "run_id": stale.get("run_id"),
            "workflow": stale.get("workflow"),
            "head_branch": stale.get("head_branch"),
            "reason": "newer_push_run_green",
            "superseded_by": green,
        }));
        if let Some(run_id) = run_id_key(stale) {
            repaired_ids.insert(run_id);
        }
    }
    (remaining, repaired)
}

fn newer_green_branch_run<'a>(failure: &Value, evidence: &'a Value) -> Option<&'a Value> {
    let workflow = value_string(failure, "workflow");
    let branch = value_string(failure, "head_branch");
    let failure_order = run_order(failure);
    let runs = evidence
        .get("latest_runs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    runs.filter(|run| {
        value_string(run, "workflow") == workflow
            && value_string(run, "head_branch") == branch
            && is_branch_event(&value_string(run, "event"))
            && run_order(run) > failure_order
            && run_is_completed_success(run)
    })
    .max_by_key(|run| run_order(run))
    .or_else(|| superseding_green_run(failure, evidence))
}

fn superseding_green_run<'a>(failure: &Value, evidence: &'a Value) -> Option<&'a Value> {
    let stale = evidence
        .get("stale_or_superseded")
        .and_then(Value::as_array)?;
    stale.iter().find_map(|entry| {
        if run_id_key(entry) != run_id_key(failure)
            || value_string(entry, "workflow") != value_string(failure, "workflow")
            || value_string(entry, "head_branch") != value_string(failure, "head_branch")
        {
            return None;
        }
        let superseded_by = entry.get("superseded_by")?;
        (is_branch_event(&value_string(superseded_by, "event"))
            && run_is_completed_success(superseded_by))
        .then_some(superseded_by)
    })
}

fn run_is_completed_success(run: &Value) -> bool {
    run.get("status").and_then(Value::as_str) == Some("completed")
        && matches!(
            run.get("conclusion").and_then(Value::as_str),
            Some("success" | "neutral" | "skipped")
        )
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
    let Some(job_id) = row.get("job_id").and_then(Value::as_u64) else {
        return Some("failure has no numeric job identity".to_string());
    };
    let jobs = row.get("failed_jobs").and_then(Value::as_array);
    let Some(job) = jobs
        .filter(|jobs| jobs.len() == 1)
        .and_then(|jobs| jobs.first())
    else {
        return Some("failure must identify exactly one supplying job".to_string());
    };
    if job.get("job_id").and_then(Value::as_u64) != Some(job_id)
        || row.get("log_job_id").and_then(Value::as_u64) != Some(job_id)
    {
        return Some("diagnostic evidence is not bound to the named job".to_string());
    }
    if job
        .get("failed_steps")
        .and_then(Value::as_array)
        .is_none_or(|steps| steps.len() != 1)
    {
        return Some("failed step identity is missing or ambiguous within this job".to_string());
    }
    let selected = selected_diagnostic_unit(failure);
    if failure.diagnostic_unit.is_failure_regions() && selected.is_none() {
        return Some(
            "failure regions have invalid completeness, omission accounting or attribution"
                .to_string(),
        );
    }
    if let Some(unit) = selected
        && error_signature(unit.text(), &value_string(&job["failed_steps"][0], "name"))
            .step_fallback
    {
        return Some("selected evidence contains no concrete diagnostic".to_string());
    }
    if row["log_source_complete"] == false {
        return Some("job log source is incomplete".to_string());
    }
    if selected.is_none()
        && (strip_ansi_sequences(&value_string(row, "log_excerpt"))
            .trim()
            .is_empty()
            || row.get("log_truncated").and_then(Value::as_bool) != Some(false))
    {
        return Some("job diagnostic evidence is missing or truncated".to_string());
    }
    if value_string(row, "log_source") == "job_api_log"
        && row
            .get("log_source_jobs")
            .and_then(Value::as_array)
            .is_none_or(|jobs| jobs.len() != 1 || jobs[0]["job_id"].as_u64() != Some(job_id))
    {
        return Some("fallback log evidence belongs to a different or unknown job".to_string());
    }
    let identity = &row["checkout_identity"];
    let state = match identity["state"].as_str() {
        Some("observed") => "observed",
        Some("incomplete") => "incomplete",
        Some("missing") => "missing",
        Some("ambiguous") => "ambiguous",
        _ => "unknown",
    };
    let provenance = &identity["provenance"];
    let job_id_matches = provenance["job_id"].as_u64() == Some(job_id);
    let provenance_complete = provenance["complete"].as_bool() == Some(true);
    let checkout_sha_count = row
        .get("actual_checkout_shas")
        .and_then(Value::as_array)
        .map_or(0, |shas| shas.len());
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
    let unit = failure.diagnostic_unit.as_bound()?;
    let row = &failure.row;
    let job = row["failed_jobs"].as_array()?.first()?;
    let step = job["failed_steps"].as_array()?.first()?["name"].as_str()?;
    let job_id = row["job_id"].as_u64()?;
    if !unit.matches_binding(job_id, step) {
        return None;
    }
    if unit.as_failure_regions().is_some() && row["log_source_complete"] != true {
        return None;
    }
    Some(unit)
}

/// The selected diagnostic text for a failure row whose bound unit passed
/// binding and source-completeness checks.
pub(super) fn selected_diagnostic(failure: &CapturedFailure) -> Option<&str> {
    selected_diagnostic_unit(failure).map(BoundCiDiagnosticUnit::text)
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
            .filter_map(|entry| entry.row.get("run_id").cloned())
            .collect::<Vec<_>>()
    );
    audit["retryable_errors"] = json!(deferred_errors(deferred).len());
    audit
}

pub(super) fn audit_summary(evidence: &Value, failures: &[CapturedFailure]) -> Value {
    let latest_run_ids = evidence
        .get("latest_runs")
        .and_then(Value::as_array)
        .map(|runs| {
            runs.iter()
                .filter_map(|run| run.get("run_id").cloned())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let current_failure_run_ids = failures
        .iter()
        .filter_map(|run| run.row.get("run_id").cloned())
        .collect::<Vec<_>>();
    let investigated_failure_run_ids = failures
        .iter()
        .filter(|run| run.row.get("investigated").and_then(Value::as_bool) == Some(true))
        .filter_map(|run| run.row.get("run_id").cloned())
        .collect::<Vec<_>>();
    // Errors collection already demoted after repeating across sweeps: they
    // never block filing, but the sweep's audit still names them.
    let persistent_errors = evidence
        .get("persistent_retryable_errors")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let skipped_runs = evidence
        .get("skipped_runs")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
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
        "pending_supersession": 0,
        "pending_supersession_run_ids": [],
        "persistent_retryable_errors": persistent_errors.len(),
        "persistent_retryable_error_details": persistent_errors,
    })
}

/// Count every failure held back for a possible repair, with its run ids:
/// collection's in-flight-descendant holds and filing's landed-repair holds.
pub(super) fn pending_audit(mut audit: Value, pending: &[Value]) -> Value {
    let mut run_ids = Vec::new();
    for entry in pending {
        match entry.get("run_ids").and_then(Value::as_array) {
            Some(ids) => run_ids.extend(ids.iter().cloned()),
            None => run_ids.extend(entry.get("run_id").cloned()),
        }
    }
    audit["pending_supersession"] = json!(pending.len());
    audit["pending_supersession_run_ids"] = json!(run_ids);
    audit
}

pub(super) fn filing_audit(
    mut audit: Value,
    filed: &[crate::app::task::CiSweepFilingEvidence],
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

fn present<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

/// Parse one snapshot `retryable_errors[]` or `query_errors[]` entry: the one
/// place filing reads that shape. A missing or non-string stage reads as
/// `collection`, a missing operation as `unknown`; `run_id` and `job_id`
/// default to `null`.
pub(super) fn normalize_retryable_error(error: Value) -> CiRetryableError {
    // The persisted snapshot contract uses object-shaped rows. Serde also
    // accepts a sequence for a derived struct, which can assign positional
    // values to `run_id` and `job_id`; keep malformed rows unscoped instead.
    let fields = if error.is_object() {
        SnapshotErrorFields::deserialize(&error).unwrap_or_default()
    } else {
        SnapshotErrorFields::default()
    };
    let text = |value: &Option<Value>| value.as_ref().and_then(Value::as_str).map(str::to_owned);
    let message = text(&fields.message.or(fields.error))
        .unwrap_or_else(|| "CI handoff operation failed".to_string());
    let mut parsed = CiRetryableError::new(
        text(&fields.stage).map_or(CiErrorStage::Collection, |stage| {
            CiErrorStage::from(stage.as_str())
        }),
        text(&fields.operation.or(fields.query)).map_or(CiErrorOperation::Unknown, |operation| {
            CiErrorOperation::from(operation.as_str())
        }),
        bounded_error(&message),
    )
    .with_run_id(fields.run_id.as_ref())
    .with_job_id(fields.job_id.as_ref());
    if let Some(gap) = text(&fields.gap) {
        parsed = parsed.with_gap(CiErrorGap::from(gap.as_str()));
    }
    parsed
}
