//! Outcome payloads: the ending when no cluster is complete enough to file,
//! and the `current_failures` report with every folded aggregate and the
//! task that covers it.

use orbit_common::OrbitError;
use orbit_types::workflow::CiRetryableError;
use serde_json::{Value, json};

use super::file_clusters::{DependencyFold, FiledClusters};
use super::snapshot::{FilingSnapshot, empty_snapshot_detail};
use super::{
    FilingDeferral, FilingOutcome, OUTCOME_CURRENT_FAILURES, OUTCOME_DEFERRED,
    OUTCOME_NO_CURRENT_FAILURE,
};
use crate::unit::sweep_filing::ci_failure::branch_observation::BranchRetention;
use crate::unit::sweep_filing::ci_failure::cluster::FailureCluster;
use crate::unit::sweep_filing::ci_failure::dependency_fold;
use crate::unit::sweep_filing::ci_failure::dependency_fold::{HeldWaiter, sibling_cluster_for};
use crate::unit::sweep_filing::ci_failure::evidence::{
    deferral_is_bounded, deferred_errors, filing_audit, pending_audit, retryable_pipeline_error,
};
use crate::unit::sweep_filing::ci_failure::fields::{text, value_string};

const NO_DIAGNOSTIC_DETAIL: &str =
    "investigated failures with no concrete diagnostic are listed in no_diagnostic";

/// No cluster is complete enough to file.
pub(super) fn empty_clusters_outcome(
    snapshot: FilingSnapshot,
    retention: BranchRetention,
) -> Result<FilingOutcome, OrbitError> {
    let FilingSnapshot {
        capability,
        audit,
        deferred,
        incomplete_waiters,
        no_diagnostic_waiters,
        evidence_incomplete,
        inconclusive,
        infrastructure,
        no_diagnostic,
        already_repaired,
        pending_supersession,
        excluded_branch_failures,
        ..
    } = snapshot;
    // Nothing was complete enough to file. [ORB-15517] When every gap is
    // a run-scoped error collection's history bounds — a collection or
    // investigation error, the `run_view` registration gap for a failed run
    // with no failed jobs, or the `checkout_evidence` gap for a missing
    // checkout SHA — the sweep defers them rather than failing: `deferred` is
    // never a clean
    // `no_current_failure`, and a gap that repeats for three sweeps still
    // degrades or escalates in collection. Any other gap has no such
    // bound, so it stays a retryable error.
    if !deferred.is_empty() && !deferral_is_bounded(&deferred) {
        return Err(retryable_pipeline_error(
            "collection_or_investigation",
            &audit,
            deferred_errors(&deferred)
                .into_iter()
                .map(CiRetryableError::to_json)
                .collect(),
        ));
    }
    let folded = held_waiter_folded_entries(
        &incomplete_waiters,
        &evidence_incomplete,
        &no_diagnostic_waiters,
    )
    .collect::<Vec<_>>();
    let outcome = if !deferred.is_empty() {
        OUTCOME_DEFERRED
    } else if retention.attributed.is_empty()
        && retention.deferred_attribution.is_empty()
        && excluded_branch_failures.is_empty()
        && evidence_incomplete.is_empty()
        && incomplete_waiters.is_empty()
        && retention.observation_errors.is_empty()
        && infrastructure.is_empty()
        && no_diagnostic.is_empty()
    {
        OUTCOME_NO_CURRENT_FAILURE
    } else {
        OUTCOME_CURRENT_FAILURES
    };
    let detail = if !no_diagnostic.is_empty() {
        if deferred.is_empty() {
            NO_DIAGNOSTIC_DETAIL
        } else {
            "investigated failures with no concrete diagnostic are listed in no_diagnostic. \
             Other failures with incomplete evidence are deferred to a later sweep"
        }
    } else if !infrastructure.is_empty() && deferred.is_empty() {
        "the current failures carry a declared infrastructure signature, so no task is \
         filed for them; nothing here is a CI pass"
    } else if deferred.is_empty()
        && evidence_incomplete.is_empty()
        && !incomplete_waiters.is_empty()
        && inconclusive.is_empty()
        && retention.deferred_attribution.is_empty()
    {
        "dependency-only waiter(s) were withheld because their failed leaf job has persistent \
         incomplete evidence; nothing here is a CI pass"
    } else if deferred.is_empty()
        && !evidence_incomplete.is_empty()
        && inconclusive.is_empty()
        && retention.deferred_attribution.is_empty()
        && retention.attributed.is_empty()
        && excluded_branch_failures.is_empty()
    {
        if evidence_incomplete.iter().all(|entry| {
            entry.get("outcome").and_then(Value::as_str) == Some("repaired_pending_rerun")
        }) {
            "landing-branch evidence-incomplete failure(s) predating a completed repair are \
             suppressed pending a newer run; nothing here is a CI pass"
        } else {
            "landing-branch failure(s) with persistent incomplete evidence are tracked in \
             evidence_incomplete; nothing here is a CI pass"
        }
    } else if deferred.is_empty() {
        empty_snapshot_detail(
            inconclusive.is_empty(),
            retention.deferred_attribution.is_empty(),
        )
    } else {
        "every current failure's evidence is incomplete for a retryable, run-scoped reason; \
         each is deferred to a later sweep, which files it once its evidence is complete, \
         and nothing here is a CI pass"
    };
    let mut final_audit = pending_audit(audit, &pending_supersession);
    final_audit["folded_count"] = json!(folded.len());
    final_audit["folded"] = json!(folded);
    let deferral = (!deferred.is_empty()).then(|| FilingDeferral::RunEvidenceIncomplete {
        deferred_count: deferred.len(),
        run_ids: deferred
            .iter()
            .map(|entry| entry.row.run.run_id.clone())
            .collect(),
    });
    Ok(FilingOutcome {
        report: json!({
            "outcome": outcome,
            "capability": capability,
            "clusters": 0,
            "filed_count": 0,
            "filed": [],
            "pilot_candidate_count": 0,
            "pilot_candidates": [],
            "skipped_existing": [],
            "withheld": [],
            "folded_count": folded.len(),
            "folded": folded,
            "skipped_over_cap": [],
            "deferred_count": deferred.len(),
            "deferred": deferred,
            "evidence_incomplete": evidence_incomplete,
            "inconclusive": inconclusive,
            "infrastructure": infrastructure,
            "no_diagnostic": no_diagnostic,
            "already_repaired": already_repaired,
            "pending_supersession": pending_supersession,
            "attributed": retention.attributed,
            "deferred_attribution": retention.deferred_attribution,
            "excluded_branch_failures": excluded_branch_failures,
            "audit": final_audit,
            "detail": detail,
        }),
        deferral,
    })
}

pub(super) fn current_failures_outcome(
    snapshot: FilingSnapshot,
    clusters: &[FailureCluster],
    fold: &DependencyFold,
    filed: FiledClusters,
    attributed: Vec<Value>,
    deferred_attribution: Vec<Value>,
    repair_assessments: Vec<Value>,
) -> Result<FilingOutcome, OrbitError> {
    let FilingSnapshot {
        capability,
        max_tasks,
        audit,
        deferred,
        incomplete_waiters,
        no_diagnostic_waiters,
        evidence_incomplete,
        inconclusive,
        infrastructure,
        no_diagnostic,
        already_repaired,
        pending_supersession,
        excluded_branch_failures,
        ..
    } = snapshot;
    let FiledClusters {
        filed,
        pilot_candidates,
        skipped_existing,
        withheld,
        skipped_over_cap,
        folded_clusters,
    } = filed;
    let DependencyFold {
        refs_by_cluster,
        folded_indices,
        sibling_index,
        ..
    } = fold;
    // Report every folded aggregate with the task that covers it: the owner its
    // dependency chain reaches, which can be several folds away from its record.
    let task_id_for_failure_key = |failure_key: &str| -> Option<String> {
        filed
            .iter()
            .find(|entry| entry.failure_key == failure_key)
            .map(|entry| entry.task_id.clone())
            .or_else(|| {
                skipped_existing
                    .iter()
                    .find(|entry| {
                        entry.get("failure_key").and_then(Value::as_str) == Some(failure_key)
                    })
                    .and_then(|entry| {
                        entry
                            .get("task_id")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned)
                    })
            })
            .filter(|task_id| !task_id.is_empty())
    };
    let mut folded: Vec<Value> = folded_clusters
        .iter()
        .map(|&folded_index| {
            let cluster = &clusters[folded_index];
            let refs = refs_by_cluster[folded_index].clone().unwrap_or_default();
            let mut dependency_jobs: Vec<String> = Vec::new();
            let mut folded_into_jobs: Vec<String> = Vec::new();
            let mut folded_into_failure_keys: Vec<String> = Vec::new();
            for reference in &refs {
                if !dependency_jobs.contains(&reference.job_name) {
                    dependency_jobs.push(reference.job_name.clone());
                }
                if let Some(target) = sibling_cluster_for(sibling_index, reference) {
                    let sibling = &clusters[target];
                    if !folded_into_jobs.contains(&sibling.job) {
                        folded_into_jobs.push(sibling.job.clone());
                    }
                    if !folded_into_failure_keys.contains(&sibling.failure_key) {
                        folded_into_failure_keys.push(sibling.failure_key.clone());
                    }
                }
            }
            let covered_by_task_id = dependency_fold::fold_owner_indices(
                sibling_index,
                refs_by_cluster,
                folded_indices,
                folded_index,
            )
            .into_iter()
            .find_map(|owner| task_id_for_failure_key(&clusters[owner].failure_key))
            .unwrap_or_default();
            json!({
                "outcome": "folded",
                "reason": "dependency_only_failure",
                "match_kind": "dependency_fold",
                "failure_key": cluster.failure_key,
                "cluster_key": cluster.cluster_key,
                "workflow": cluster.workflow,
                "job": cluster.job,
                "jobs": cluster.jobs.iter().cloned().collect::<Vec<_>>(),
                "run_ids": cluster.run_ids(),
                "run_urls": cluster.run_urls(),
                "dependency_jobs": dependency_jobs,
                "folded_into_jobs": folded_into_jobs,
                "folded_into_failure_keys": folded_into_failure_keys,
                "task_id": covered_by_task_id,
                "covered_by_task_id": covered_by_task_id,
            })
        })
        .collect();
    folded.extend(held_waiter_folded_entries(
        &incomplete_waiters,
        &evidence_incomplete,
        &no_diagnostic_waiters,
    ));
    let mut final_audit = pending_audit(
        filing_audit(audit, &filed, &skipped_existing),
        &pending_supersession,
    );
    final_audit["withheld_count"] = json!(withheld.len());
    final_audit["withheld"] = json!(withheld);
    final_audit["deferred_attribution"] = json!(deferred_attribution);
    final_audit["folded_count"] = json!(folded.len());
    final_audit["folded"] = json!(folded);
    let mut report = json!({
        "outcome": OUTCOME_CURRENT_FAILURES,
        "capability": capability,
        "clusters": clusters.len(),
        "filed_count": filed.len(),
        "filed": filed,
        "pilot_candidate_count": pilot_candidates.len(),
        "pilot_candidates": pilot_candidates,
        "skipped_existing": skipped_existing,
        "withheld": withheld,
        "folded_count": folded.len(),
        "folded": folded,
        "repair_assessments": repair_assessments,
        "attributed": attributed,
        "deferred_attribution": deferred_attribution,
        "excluded_branch_failures": excluded_branch_failures,
        "skipped_over_cap": skipped_over_cap,
        "deferred_count": deferred.len(),
        "deferred": deferred,
        "evidence_incomplete": evidence_incomplete,
        "inconclusive": inconclusive,
        "infrastructure": infrastructure,
        "no_diagnostic": no_diagnostic,
        "already_repaired": already_repaired,
        "pending_supersession": pending_supersession,
        "max_tasks": max_tasks,
        "audit": final_audit,
    });
    if filed.is_empty() && !no_diagnostic.is_empty() {
        report["detail"] = json!(NO_DIAGNOSTIC_DETAIL);
    }
    Ok(FilingOutcome {
        report,
        deferral: None,
    })
}

fn held_waiter_folded_entries<'a>(
    incomplete_waiters: &'a [HeldWaiter],
    evidence_incomplete: &'a [Value],
    no_diagnostic_waiters: &'a [HeldWaiter],
) -> impl Iterator<Item = Value> + 'a {
    incomplete_waiters
        .iter()
        .map(move |item| {
            (
                item,
                "dependency_leaf_evidence_incomplete",
                evidence_incomplete,
            )
        })
        .chain(
            no_diagnostic_waiters
                .iter()
                .map(|item| (item, "dependency_leaf_no_diagnostic", &[][..])),
        )
        .map(|(item, reason, owners)| {
            let waiter = &item.failure;
            let workflow = text(waiter.run.workflow.as_deref());
            let head_branch = text(waiter.run.head_branch.as_deref());
            let job = waiter
                .failed_jobs
                .as_ref()
                .and_then(|jobs| jobs.first())
                .map(|job| text(job.name.as_deref()))
                .unwrap_or_default();
            let owner = owners.iter().find(|entry| {
                value_string(entry, "workflow") == workflow
                    && value_string(entry, "head_branch") == head_branch
            });
            let covered_by_task_id = owner
                .and_then(|entry| entry.get("task_id").and_then(Value::as_str))
                .unwrap_or_default()
                .to_string();
            let folded_into_failure_keys: Vec<String> = owner
                .and_then(|entry| entry.get("failure_key").and_then(Value::as_str))
                .map(|key| vec![key.to_string()])
                .unwrap_or_default();
            json!({
                "outcome": "folded",
                "reason": reason,
                "match_kind": "dependency_fold",
                "workflow": workflow,
                "job": job,
                "jobs": if job.is_empty() { vec![] } else { vec![job] },
                "run_ids": waiter.run.run_id.present().into_iter().collect::<Vec<_>>(),
                "run_urls": waiter.run.url.present().into_iter().collect::<Vec<_>>(),
                "dependency_jobs": item.dependency_jobs,
                "folded_into_jobs": item.folded_into_jobs,
                "folded_into_failure_keys": folded_into_failure_keys,
                "task_id": covered_by_task_id,
                "covered_by_task_id": covered_by_task_id,
            })
        })
}
