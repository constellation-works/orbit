use orbit_common::OrbitError;
use orbit_types::task::{
    MUTATION_PROPOSAL_ARTIFACT_DIR, MUTATION_RECEIPT_ARTIFACT_DIR, Task, TaskArtifact,
    canonical_artifact_path, is_mutation_proposal_artifact, is_mutation_receipt_artifact,
};
use orbit_types::workflow::{
    REVIEW_MANIFEST_ARTIFACT, REVIEW_REPORT_ARTIFACT, ReviewManifest, ReviewReport,
    is_reserved_review_artifact,
};

use crate::OrbitRuntime;
use crate::app::task;
use crate::runtime::Stored;

/// Admit only review decisions understood by the merge gate. Keep the caller's
/// case and alias, trimming only the surrounding whitespace; empty clears.
pub(super) fn validate_pr_status(value: &str) -> Result<Option<String>, OrbitError> {
    let value = value.trim();
    match orbit_engine::normalize_review_decision(value).as_str() {
        "" => Ok(None),
        "APPROVED" | "CHANGES_REQUESTED" => Ok(Some(value.to_string())),
        _ => Err(OrbitError::InvalidInput(format!(
            "unknown PR status '{value}': expected `approve` or `request-changes` (empty string clears)"
        ))),
    }
}

/// Admit an artifact a caller other than Orbit's system writer supplies for
/// an owner task it can read: [`admit_agent_artifact`], except that a
/// `mutation-proposals/` path is admitted as a validated proposal for one of
/// `task`'s granted tools [granted-tools §4], and a reviewer's report must
/// name the attempt the gate issued for `task`.
pub(crate) fn admit_task_artifact(
    runtime: &OrbitRuntime,
    task: &Task,
    artifact: &mut TaskArtifact,
) -> Result<(), OrbitError> {
    artifact.path = canonical_artifact_path(&artifact.path)?;
    if is_mutation_proposal_artifact(&artifact.path) {
        return task::admit_mutation_proposal(runtime, task, artifact);
    }
    admit_agent_artifact(artifact)?;
    ensure_report_names_issued_attempt(runtime.stored(), task, artifact)
}

/// Refuse a reviewer's report that names an attempt other than the one the
/// gate issued, while the reviewer can still correct it. The gate records the
/// issued attempt in `task`'s review manifest; settlement would otherwise
/// find the mismatch only after the reviewer stopped and void a complete
/// review. No manifest means no attempt was issued here, so any attempt id
/// passes. The error names the issued id, so the reviewer sets it and
/// attaches again.
fn ensure_report_names_issued_attempt(
    stored: &Stored,
    task: &Task,
    artifact: &TaskArtifact,
) -> Result<(), OrbitError> {
    if artifact.path != REVIEW_REPORT_ARTIFACT {
        return Ok(());
    }
    let Some(manifest) = task::get_task_artifact(stored, &task.id, REVIEW_MANIFEST_ARTIFACT)?
    else {
        return Ok(());
    };
    let Ok(manifest) = serde_json::from_slice::<ReviewManifest>(&manifest.content) else {
        return Ok(());
    };
    // `admit_agent_artifact` already refused a report outside the contract.
    let report = ReviewReport::parse(&artifact.content).map_err(|error| {
        OrbitError::InvalidInput(format!(
            "{REVIEW_REPORT_ARTIFACT} does not match the review report contract: {error}"
        ))
    })?;
    if report.attempt_id != manifest.attempt_id {
        return Err(OrbitError::InvalidInput(format!(
            "report_attempt_mismatch: {REVIEW_REPORT_ARTIFACT} names attempt `{}` but the gate \
             issued attempt `{issued}` in {REVIEW_MANIFEST_ARTIFACT}; set `attempt_id` to \
             `{issued}` and attach the report again",
            report.attempt_id,
            issued = manifest.attempt_id
        )));
    }
    Ok(())
}

/// Canonicalize an artifact a caller other than Orbit's system writer
/// supplies, and refuse it in a reserved name: the review namespace and
/// mutation application receipts and sealed pilot assessments. Gate records are certificates and
/// authority, and a receipt suppresses re-application through its key, not
/// agent claims, so every agent- or operator-originated write applies this
/// one rule: task updates, task starts and a claimed worker's claim evidence,
/// which a remote owner's broker also reaches. The only exception is the live
/// reviewer's schema-checked report; the store retains its revisions and
/// settlement certifies it. A mutation proposal is refused here too: only
/// [`admit_task_artifact`], on an owner task update, can validate one against
/// the task's grant.
pub(crate) fn admit_agent_artifact(artifact: &mut TaskArtifact) -> Result<(), OrbitError> {
    artifact.path = canonical_artifact_path(&artifact.path)?;
    if artifact.path.starts_with("pilot/assessment-") {
        return Err(OrbitError::InvalidInput(
            "pilot assessment artifacts are sealed evidence; attach supporting material at a different path".into(),
        ));
    }
    if is_mutation_receipt_artifact(&artifact.path) {
        return Err(OrbitError::InvalidInput(format!(
            "{} is reserved for the pipeline's system writer: only applying a reviewed mutation proposal writes `{MUTATION_RECEIPT_ARTIFACT_DIR}/` receipts",
            artifact.path
        )));
    }
    if is_mutation_proposal_artifact(&artifact.path) {
        return Err(OrbitError::InvalidInput(format!(
            "{} is a mutation proposal: `{MUTATION_PROPOSAL_ARTIFACT_DIR}/` artifacts are admitted only through an owner task update, never as claimed-worker evidence",
            artifact.path
        )));
    }
    if !is_reserved_review_artifact(&artifact.path) {
        return Ok(());
    }
    if artifact.path != REVIEW_REPORT_ARTIFACT {
        return Err(OrbitError::InvalidInput(format!(
            "{} is reserved for the review gate's system writer: the entire `review-` prefix (any ASCII case) is reserved; rename ordinary supporting evidence to a nonreserved name (for example `examination-checks.json`)",
            artifact.path
        )));
    }
    ReviewReport::parse_attachment(&artifact.content).map_err(|error| {
        OrbitError::InvalidInput(format!(
            "{REVIEW_REPORT_ARTIFACT} does not match the review report contract: {error}"
        ))
    })?;
    Ok(())
}
