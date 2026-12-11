//! Landing-branch and task-branch failures: which current failures belong to a
//! landing checkout, which belong to a task branch's owner, and the typed
//! compiler observations retained on an open owner.

use orbit_common::OrbitError;
use orbit_common::security::release::sha256_hex;
use orbit_engine::ci_run_event::is_branch_event;
use orbit_store::contract::BranchObservationOutcome;
use orbit_types::task::{CiFailureCheck, is_valid_orb_task_id};
use orbit_types::workflow::{
    CiErrorOperation, CiErrorStage, CiEvidenceSnapshot, CiFailureRow, CiRetryableError,
    ConventionTemplate, DEFAULT_BRANCH_PREFIX,
};
use serde_json::Value;

use super::CI_FAILURE_KEY_TAG_PREFIX;
use crate::app::task;
use crate::app::task::ci_sweep_resolution::{CiCompilerObservation, ci_failure_check};
use crate::runtime::Stored;
use crate::unit::sweep_filing::bounded_error;
use crate::unit::sweep_filing::ci_failure::branch_observation::{
    claimed_entry, retain_owner_receipt,
};
use crate::unit::sweep_filing::ci_failure::cluster::FailureCluster;
use crate::unit::sweep_filing::ci_failure::evidence::{
    CapturedFailure, DeferralKind, DeferredFailure,
};
use crate::unit::sweep_filing::ci_failure::fields::text;

/// Current failures split by checkout: the landing failures left to file, the
/// task-branch failures retained on their owner, and the branch failures
/// with no owner.
pub(super) struct BranchPartition {
    pub(super) complete: Vec<CapturedFailure>,
    pub(super) branch_observations: Vec<(String, CiFailureRow)>,
    pub(super) excluded_branch_failures: Vec<CiFailureRow>,
}

/// An owner lookup that fails is deferred, so `deferred` gains one entry per
/// such failure.
pub(super) fn partition_branch_failures(
    runtime: &Stored,
    evidence: &CiEvidenceSnapshot,
    complete: Vec<CapturedFailure>,
    deferred: &mut Vec<DeferredFailure>,
) -> BranchPartition {
    // Recheck old/replayed snapshots too: ref_kind and the PR/event head alone
    // do not prove the failing checkout belongs to a landing branch.
    let (complete, branch_failures): (Vec<_>, Vec<_>) = complete
        .into_iter()
        .partition(|failure| landing_checkout(evidence, &failure.row));
    let mut branch_observations = Vec::new();
    let mut excluded_branch_failures = Vec::new();
    for failure in branch_failures {
        let Some(owner) = task_branch_owner(
            &runtime
                .base()
                .settings()
                .pr_settings()
                .conventions
                .branch_name,
            &failure.row,
        ) else {
            excluded_branch_failures.push(failure.row);
            continue;
        };
        match task::get_task(runtime, &owner) {
            Ok(_) => branch_observations.push((owner, failure.row)),
            Err(error) => deferred.push(DeferredFailure {
                row: failure.row.clone(),
                reasons: vec![
                    CiRetryableError::new(
                        CiErrorStage::Registration,
                        CiErrorOperation::TaskBranchOwner,
                        bounded_error(&error.to_string()),
                    )
                    .with_run_id(Some(&failure.row.run.run_id.to_json()))
                    .with_job_id(Some(&failure.row.job_id.to_json())),
                ],
                kind: DeferralKind::BranchOwner,
            }),
        }
    }
    BranchPartition {
        complete,
        branch_observations,
        excluded_branch_failures,
    }
}

/// Branch-event runs (push, schedule or dispatch) may describe an older
/// landing commit; PR/queue checkouts must match a currently observed landing
/// tip. Never substitute the PR's source SHA.
fn landing_checkout(evidence: &CiEvidenceSnapshot, failure: &CiFailureRow) -> bool {
    let Some([checkout]) = failure.run.actual_checkout_shas.as_deref() else {
        return false;
    };
    if checkout.is_empty() {
        return false;
    }
    evidence.heads.iter().flatten().any(|head| {
        matches!(head.kind.as_deref(), Some("integration" | "release"))
            && (head.current_head_sha.as_deref() == Some(checkout.as_str())
                || (failure.run.event.as_deref().is_some_and(is_branch_event)
                    && head.branch.is_some()
                    && head.branch.as_deref() == failure.run.head_branch.as_deref()
                    && failure.run.event_reported_head_sha.as_deref() == Some(checkout.as_str())))
    })
}

/// The task a failing run's head branch belongs to, read through the
/// workspace's branch template (`orbit/<TASK-ID>-…` by default).
fn task_branch_owner(
    branch_template: &ConventionTemplate,
    failure: &CiFailureRow,
) -> Option<String> {
    let branch = failure.run.head_branch.as_deref()?;
    branch_template.branch_task_id(branch, DEFAULT_BRANCH_PREFIX, &is_valid_orb_task_id)
}

/// Retain a typed receipt with each comment, backfilling either half a legacy
/// or partial write left out. Returns one `deferred_attribution` entry per
/// observation a protecting claim holds until it settles.
pub(super) fn retain_compiler_observations(
    runtime: &Stored,
    owner: &str,
    cluster: &FailureCluster,
    known_checks: &[CiFailureCheck],
) -> Result<Vec<Value>, OrbitError> {
    let mut deferred = Vec::new();
    for run in &cluster.runs {
        let row = &run.row;
        let check = ci_failure_check(row);
        if let Some(check) = &check
            && known_checks.iter().any(|known| {
                known.branch == check.branch
                    && known.workflow == check.workflow
                    && known.job == check.job
            })
        {
            continue;
        }
        let observation = CiCompilerObservation {
            run_id: row.run.run_id.display(),
            run_url: text(row.run.url.as_deref()).to_owned(),
            checkout: cluster.tested_commit.clone(),
            failure_key: cluster.failure_key.clone(),
            check,
        };
        let content = serde_json::to_string(&observation)
            .map_err(|error| OrbitError::InvalidInput(error.to_string()))?;
        let path = format!(
            "ci-compiler-observations/{}.json",
            sha256_hex(content.as_bytes())
        );
        let message = format!(
            "CI compiler observation: run `{}` {}; checkout `{}`; exact failure key `{CI_FAILURE_KEY_TAG_PREFIX}{}`.",
            observation.run_id, observation.run_url, observation.checkout, observation.failure_key,
        );
        let already_commented = task::get_task_comments(runtime, owner)?
            .iter()
            .any(|comment| comment.message == message);
        let artifact = task::get_task_artifact(runtime, owner, &path)?;
        if let Some(artifact) = &artifact {
            let stored: CiCompilerObservation = serde_json::from_slice(&artifact.content)
                .map_err(|error| OrbitError::InvalidInput(error.to_string()))?;
            if stored != observation {
                return Err(OrbitError::InvalidInput(
                    "compiler observation receipt does not match its identity".into(),
                ));
            }
        }
        // The receipt and the comment land together, but older writes may
        // have left only one of them.
        if artifact.is_some() && already_commented {
            continue;
        }
        let comment = (!already_commented).then_some(message);
        let outcome =
            retain_owner_receipt(runtime, owner, Some(row), path.clone(), content, comment)?;
        if matches!(outcome, BranchObservationOutcome::Deferred { .. }) {
            deferred.push(claimed_entry(owner, row, &path));
        }
    }
    Ok(deferred)
}
