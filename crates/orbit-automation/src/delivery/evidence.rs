//! Deterministic validation of typed examination evidence against frozen input.

use chrono::{DateTime, Utc};
use orbit_types::workflow::automation::*;
use std::collections::{BTreeMap, BTreeSet};

use super::digest;
use crate::AutomationError;

/// Shortest rationale settlement accepts for one delivery's verdict.
pub const MIN_RATIONALE_CHARS: usize = 40;

/// First frozen identity field where coverage evidence differs from its batch attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityMismatch {
    /// Settlement's typed refusal code for this mismatch group.
    pub reason: &'static str,
    /// Exact field path that differed (for example `from_exclusive.commit`).
    pub field: &'static str,
    /// Value frozen on the batch attempt (or `"<none>"` when `action_id` is unset).
    pub expected: String,
    /// Value supplied in the coverage evidence.
    pub given: String,
}

impl std::fmt::Display for IdentityMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "`{}` expected `{}`, got `{}`",
            self.field, self.expected, self.given
        )
    }
}

/// Facts supplied by Core after task/run authority, provenance and object checks.
pub struct EvidenceFacts {
    pub bytes: Vec<u8>,
    pub reference: String,
    pub submitted_by: String,
    pub artifact_digest: String,
    pub authorized: bool,
    pub source_verified: bool,
    /// Core proved the action stopped (its task is terminal, its run ended),
    /// so these bytes are final: invalid evidence settles the attempt rather
    /// than waiting for a resubmission that can no longer arrive.
    pub action_stopped: bool,
    /// Every path the `before..after` diff of each frozen delivery changes,
    /// keyed by delivery key, as Core read it from the verified source.
    pub changed_paths: BTreeMap<String, Vec<String>>,
}

/// Compare the frozen identity fields of `evidence` against `attempt`.
///
/// Returns the first field that differs, with both the expected and given
/// values, or `Ok(())` when every frozen field matches. Both attachment
/// screening and settlement call this single check.
pub fn check_frozen_identity(
    attempt: &BatchAttempt,
    evidence: &CoverageEvidence,
) -> Result<(), IdentityMismatch> {
    let batch = &attempt.batch;
    let mismatch = |reason, field, expected: String, given: String| {
        Err(IdentityMismatch {
            reason,
            field,
            expected,
            given,
        })
    };

    // The evidence must name the exact batch and attempt whose input it was frozen against.
    // Version 1 named commits only, which a reviewer can produce without
    // reading anything; receipts accepted under it stay settled.
    if evidence.schema_version != COVERAGE_EVIDENCE_SCHEMA_VERSION {
        return mismatch(
            "unsupported_schema_version",
            "schema_version",
            COVERAGE_EVIDENCE_SCHEMA_VERSION.to_string(),
            evidence.schema_version.to_string(),
        );
    }

    if evidence.batch_id != batch.id {
        return mismatch(
            "batch_or_attempt_mismatch",
            "batch_id",
            batch.id.clone(),
            evidence.batch_id.clone(),
        );
    }

    if evidence.consumer != batch.consumer {
        return mismatch(
            "batch_or_attempt_mismatch",
            "consumer",
            batch.consumer.clone(),
            evidence.consumer.clone(),
        );
    }

    if evidence.epoch != batch.epoch {
        return mismatch(
            "batch_or_attempt_mismatch",
            "epoch",
            batch.epoch.clone(),
            evidence.epoch.clone(),
        );
    }

    if evidence.input_digest != attempt.input_digest {
        return mismatch(
            "batch_or_attempt_mismatch",
            "input_digest",
            attempt.input_digest.clone(),
            evidence.input_digest.clone(),
        );
    }

    if attempt.action_id.as_deref() != Some(evidence.action_id.as_str()) {
        return mismatch(
            "batch_or_attempt_mismatch",
            "action_id",
            attempt
                .action_id
                .clone()
                .unwrap_or_else(|| "<none>".to_string()),
            evidence.action_id.clone(),
        );
    }

    if evidence.attempt != attempt.attempt {
        return mismatch(
            "batch_or_attempt_mismatch",
            "attempt",
            attempt.attempt.to_string(),
            evidence.attempt.to_string(),
        );
    }

    if evidence.coverage != batch.coverage {
        return mismatch(
            "batch_or_attempt_mismatch",
            "coverage",
            batch.coverage.to_string(),
            evidence.coverage.to_string(),
        );
    }

    if evidence.from_exclusive.commit != batch.from_exclusive.commit {
        return mismatch(
            "revision_mismatch",
            "from_exclusive.commit",
            batch.from_exclusive.commit.clone(),
            evidence.from_exclusive.commit.clone(),
        );
    }

    if evidence.from_exclusive.tree != batch.from_exclusive.tree {
        return mismatch(
            "revision_mismatch",
            "from_exclusive.tree",
            batch.from_exclusive.tree.clone(),
            evidence.from_exclusive.tree.clone(),
        );
    }

    if evidence.through_inclusive.commit != batch.through_inclusive.commit {
        return mismatch(
            "revision_mismatch",
            "through_inclusive.commit",
            batch.through_inclusive.commit.clone(),
            evidence.through_inclusive.commit.clone(),
        );
    }

    if evidence.through_inclusive.tree != batch.through_inclusive.tree {
        return mismatch(
            "revision_mismatch",
            "through_inclusive.tree",
            batch.through_inclusive.tree.clone(),
            evidence.through_inclusive.tree.clone(),
        );
    }

    Ok(())
}

pub fn validate(
    attempt: &BatchAttempt,
    facts: &EvidenceFacts,
    now: DateTime<Utc>,
) -> Result<AcceptedCoverage, AutomationError> {
    let invalid = |reason: &str| AutomationError::Evidence(reason.into());

    if !facts.authorized {
        return Err(invalid("unauthorized_submitter"));
    }

    if !facts.source_verified {
        return Err(invalid("source_unverifiable"));
    }

    if facts.bytes.len() > 1_048_576 || facts.bytes.is_empty() {
        return Err(invalid("invalid_size"));
    }

    let evidence: CoverageEvidence =
        serde_json::from_slice(&facts.bytes).map_err(|e| invalid(&format!("malformed: {e}")))?;

    let batch = &attempt.batch;
    let evidence_digest = digest(&facts.bytes);

    if evidence_digest != facts.artifact_digest
        || facts.reference.is_empty()
        || facts.submitted_by.is_empty()
    {
        return Err(invalid("provenance_mismatch"));
    }

    check_frozen_identity(attempt, &evidence).map_err(|mismatch| invalid(mismatch.reason))?;

    if !evidence.examination_complete
        || evidence.examined_commits != batch.commits
        || evidence.examined_deliveries
            != batch
                .deliveries
                .iter()
                .map(|d| d.key.clone())
                .collect::<Vec<_>>()
    {
        return Err(invalid("incomplete_examination"));
    }

    if evidence.checks.is_empty()
        || evidence.checks.iter().any(|check| {
            check.subject.trim().is_empty()
                || check.method.trim().is_empty()
                || check.observation.trim().is_empty()
        })
    {
        return Err(invalid("missing_checks"));
    }

    validate_deliveries(batch, &evidence.delivery_examinations, &facts.changed_paths)
        .map_err(invalid)?;

    if batch.coverage == CoverageClass::ScopedSecurityReviewV1
        || batch.security.is_some()
        || evidence.security.is_some()
    {
        validate_security(batch, &evidence).map_err(invalid)?;
    }

    Ok(AcceptedCoverage {
        batch_id: batch.id.clone(),
        action_id: evidence.action_id,
        input_digest: attempt.input_digest.clone(),
        evidence_digest,
        evidence: facts.bytes.clone(),
        evidence_reference: facts.reference.clone(),
        submitted_by: facts.submitted_by.clone(),
        accepted_at: now,
    })
}

/// Each frozen delivery needs exactly one examination whose examined and
/// skipped paths together are its changed paths, with a typed verdict and a
/// rationale of its own.
fn validate_deliveries(
    batch: &CoverageBatch,
    examinations: &[DeliveryExamination],
    changed_paths: &BTreeMap<String, Vec<String>>,
) -> Result<(), &'static str> {
    let mut by_key = BTreeMap::new();
    for examination in examinations {
        if by_key
            .insert(examination.delivery.as_str(), examination)
            .is_some()
        {
            return Err("duplicate_delivery_examination");
        }
    }
    if by_key.len() != batch.deliveries.len() {
        return Err("missing_delivery_examination");
    }

    let mut rationales = BTreeSet::new();
    for delivery in &batch.deliveries {
        let examination = by_key
            .get(delivery.key.as_str())
            .ok_or("missing_delivery_examination")?;
        let changed = changed_paths
            .get(&delivery.key)
            .ok_or("changed_paths_unavailable")?;

        let mut covered = BTreeSet::new();
        let skipped = examination.skipped_paths.iter().map(|skipped| {
            (!skipped.reason.trim().is_empty())
                .then_some(skipped.path.as_str())
                .ok_or("skipped_path_without_reason")
        });
        for path in examination
            .examined_paths
            .iter()
            .map(|path| Ok(path.as_str()))
            .chain(skipped)
        {
            if !covered.insert(path?) {
                return Err("examined_paths_mismatch");
            }
        }
        if covered != changed.iter().map(String::as_str).collect() {
            return Err("examined_paths_mismatch");
        }

        if let DeliveryVerdict::Findings(ids) = &examination.verdict
            && (ids.is_empty() || ids.iter().any(|id| id.trim().is_empty()))
        {
            return Err("invalid_verdict");
        }

        let rationale = examination.rationale.trim();
        if rationale.chars().count() < MIN_RATIONALE_CHARS || !rationales.insert(rationale) {
            return Err("trivial_rationale");
        }
    }
    Ok(())
}

/// Validate the structured security coverage attestation for a scoped security
/// review batch. Skipped, failed, incomplete, stale, unverified-boundary, or
/// gap-carrying reviews are refused so security coverage never advances.
fn validate_security(
    batch: &CoverageBatch,
    evidence: &CoverageEvidence,
) -> Result<(), &'static str> {
    let scope = batch
        .security
        .as_ref()
        .ok_or("missing_batch_security_scope")?;
    let report = evidence
        .security
        .as_ref()
        .ok_or("missing_security_report")?;

    if report.base != batch.from_exclusive || report.head != batch.through_inclusive {
        return Err("security_revision_mismatch");
    }

    if report.affected_boundaries != scope.affected_boundaries {
        return Err("security_boundaries_mismatch");
    }

    if !report.decision.advances_coverage() {
        return Err("security_decision_not_certified");
    }

    if !report.unresolved_gaps.is_empty() {
        return Err("security_unresolved_gaps");
    }

    if report.commit_coverage != scope.commits {
        return Err("security_commit_coverage_mismatch");
    }

    let mut by_boundary = BTreeMap::new();
    for entry in &report.boundary_evidence {
        if by_boundary.insert(entry.boundary, entry).is_some() {
            return Err("duplicate_boundary_evidence");
        }
    }
    if by_boundary.len() != scope.affected_boundaries.len() {
        return Err("security_boundary_evidence_incomplete");
    }

    for &boundary in &scope.affected_boundaries {
        let entry = by_boundary
            .get(&boundary)
            .ok_or("security_boundary_evidence_incomplete")?;
        if entry.status == BoundaryCheckStatus::Gap {
            return Err("security_unresolved_gaps");
        }
        if entry.property.trim().is_empty()
            || entry.supporting_evidence.is_empty()
            || entry
                .supporting_evidence
                .iter()
                .any(|item| item.trim().is_empty())
        {
            return Err("security_boundary_evidence_incomplete");
        }
        let expected_paths: BTreeSet<&str> = scope
            .deliveries
            .iter()
            .flat_map(|delivery| {
                delivery
                    .boundary_paths
                    .get(&boundary)
                    .into_iter()
                    .flatten()
                    .map(String::as_str)
            })
            .collect();
        let reported_paths: BTreeSet<&str> = entry
            .examined_paths
            .iter()
            .map(|path| path.trim())
            .filter(|path| !path.is_empty())
            .collect();
        if !expected_paths.is_subset(&reported_paths)
            || reported_paths.len() != entry.examined_paths.len()
        {
            return Err("security_boundary_paths_incomplete");
        }
    }

    let any_delivery_finding = evidence
        .delivery_examinations
        .iter()
        .any(|exam| matches!(exam.verdict, DeliveryVerdict::Findings(_)));
    let any_boundary_finding = report
        .boundary_evidence
        .iter()
        .any(|entry| entry.status == BoundaryCheckStatus::FindingFiled);

    match report.decision {
        SecurityReviewDecision::Clean => {
            if any_delivery_finding || any_boundary_finding || !evidence.findings.is_empty() {
                return Err("security_decision_inconsistent");
            }
        }
        SecurityReviewDecision::FindingsRecorded => {
            if (!any_delivery_finding && !any_boundary_finding)
                || report.follow_up_owners.is_empty()
                || report
                    .follow_up_owners
                    .iter()
                    .any(|owner| owner.trim().is_empty())
            {
                return Err("security_decision_inconsistent");
            }
        }
        SecurityReviewDecision::Incomplete
        | SecurityReviewDecision::Skipped
        | SecurityReviewDecision::Failed => {
            return Err("security_decision_not_certified");
        }
    }

    Ok(())
}

/// Project a public-CI-safe security status from an accepted coverage receipt.
///
/// Returns `Ok(None)` for receipts that carry no security report (ordinary code review).
/// Never includes finding prose, rationales, gap text, or private task details.
pub fn public_security_status(
    receipt: &AcceptedCoverage,
) -> Result<Option<PublicSecurityStatus>, AutomationError> {
    let evidence: CoverageEvidence =
        serde_json::from_slice(&receipt.evidence).map_err(|error| {
            AutomationError::Evidence(format!("malformed receipt evidence: {error}"))
        })?;
    let Some(report) = &evidence.security else {
        return Ok(None);
    };
    let delivery_findings: usize = evidence
        .delivery_examinations
        .iter()
        .map(|exam| match &exam.verdict {
            DeliveryVerdict::Clean => 0,
            DeliveryVerdict::Findings(ids) => ids.len(),
        })
        .sum();
    let boundary_findings = report
        .boundary_evidence
        .iter()
        .filter(|entry| entry.status == BoundaryCheckStatus::FindingFiled)
        .count();
    let finding_count = delivery_findings
        .max(boundary_findings)
        .max(evidence.findings.len());
    Ok(Some(report.public_status(finding_count, true)))
}
