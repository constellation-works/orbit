//! Security risk classification and traceable per-commit security coverage contracts.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use super::SourceRevision;

/// Trust boundary domains that require scoped security review when touched.
///
/// The five named boundaries align with weekly security reviews and
/// release-readiness security coverage. [`Self::Unmapped`] is the
/// fail-closed bucket for paths that match neither a named boundary nor an
/// explicit low-risk allowlist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecurityBoundary {
    /// Role, room, and operation authorization, claims, grants, ownership and policy gates.
    Authority,
    /// Credentials, tokens, redaction, environment filtering, and shipped procedures.
    SecretHandling,
    /// Installers, updaters, release/update provenance, packaging, lockfiles and CI workflows.
    Installers,
    /// Command rendering, subprocess execution, sandboxes, supervisors and runners.
    CommandExecution,
    /// Generated prompts/context, agent instructions, templates, skills and directives.
    GeneratedContext,
    /// Fail-closed classification for paths matching neither a named boundary nor a low-risk rule.
    Unmapped,
}

impl SecurityBoundary {
    /// The five named trust boundaries (excluding the fail-closed [`Self::Unmapped`] bucket).
    pub const NAMED: &[Self] = &[
        Self::Authority,
        Self::SecretHandling,
        Self::Installers,
        Self::CommandExecution,
        Self::GeneratedContext,
    ];

    /// Stable snake_case wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Authority => "authority",
            Self::SecretHandling => "secret_handling",
            Self::Installers => "installers",
            Self::CommandExecution => "command_execution",
            Self::GeneratedContext => "generated_context",
            Self::Unmapped => "unmapped",
        }
    }
}

impl std::fmt::Display for SecurityBoundary {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Risk tier derived deterministically from changed paths (including both sides of renames).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecurityRiskLevel {
    /// Every changed path matched an explicit low-risk allowlist and no trust boundary.
    LowRisk,
    /// At least one path matched neither a named trust boundary nor a low-risk rule (fails closed).
    Unmapped,
    /// At least one path matched one or more named trust boundaries.
    TrustBoundary,
}

impl SecurityRiskLevel {
    /// Whether this risk level triggers a scoped security review without
    /// waiting for the weekly slot.
    #[must_use]
    pub const fn requires_security_review(self) -> bool {
        !matches!(self, Self::LowRisk)
    }

    /// Stable snake_case wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LowRisk => "low_risk",
            Self::Unmapped => "unmapped",
            Self::TrustBoundary => "trust_boundary",
        }
    }
}

impl std::fmt::Display for SecurityRiskLevel {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Optional workspace extensions to the built-in trust-boundary and low-risk path rules.
///
/// Built-in trust-boundary rules always stay active and take precedence over
/// `low_risk_paths`, so workspace rules can add boundary paths or declare
/// repository-specific low-risk paths without weakening built-in boundaries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecurityRiskPolicy {
    /// Additional confined relative globs per named trust boundary.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub boundaries: BTreeMap<SecurityBoundary, Vec<String>>,
    /// Additional explicit low-risk relative globs (checked only when no trust boundary matched).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub low_risk_paths: Vec<String>,
}

impl SecurityRiskPolicy {
    /// Structural validation that runs inside `orbit-types`; glob syntax is
    /// validated by `orbit-automation` using `PathFilter`.
    pub fn validate(&self) -> Result<(), crate::workflow::error::WorkflowError> {
        if self.boundaries.contains_key(&SecurityBoundary::Unmapped) {
            return Err(crate::workflow::error::WorkflowError::Invalid(
                "security_policy.boundaries cannot configure `unmapped`; \
                 unmapped paths fail closed automatically"
                    .into(),
            ));
        }
        for (boundary, patterns) in &self.boundaries {
            if patterns.iter().any(|pattern| pattern.trim().is_empty()) {
                return Err(crate::workflow::error::WorkflowError::Invalid(format!(
                    "security_policy.boundaries.{boundary} contains an empty path pattern"
                )));
            }
        }
        if self
            .low_risk_paths
            .iter()
            .any(|pattern| pattern.trim().is_empty())
        {
            return Err(crate::workflow::error::WorkflowError::Invalid(
                "security_policy.low_risk_paths contains an empty path pattern".into(),
            ));
        }
        Ok(())
    }
}

/// Deterministic security risk classification for one observed delivery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeliveryRiskClassification {
    /// The canonical delivery key (`pr:...`, `direct:...`, or `commit:...`).
    pub delivery: String,
    /// Commits belonging to this delivery, oldest first.
    pub commits: Vec<String>,
    /// Exact revision before this delivery.
    pub before: SourceRevision,
    /// Exact revision after this delivery.
    pub after: SourceRevision,
    /// Resulting risk tier for this delivery.
    pub risk: SecurityRiskLevel,
    /// Sorted, deduplicated boundaries touched by this delivery
    /// (includes `unmapped` when unmapped).
    #[serde(default)]
    pub boundaries: Vec<SecurityBoundary>,
    /// Exact changed paths (including both sides of renames) that matched each boundary.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub boundary_paths: BTreeMap<SecurityBoundary, Vec<String>>,
    /// Changed paths that matched neither a named trust boundary nor a low-risk rule.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unmapped_paths: Vec<String>,
    /// Attribution gap marker when the delivery had no Orbit landing task (e.g. `manual_commit`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unattributed: Option<String>,
}

/// Traceable per-commit security coverage record inside a frozen batch or evidence report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommitSecurityCoverage {
    /// Full commit SHA covered by this entry.
    pub commit: String,
    /// Canonical delivery key owning this commit.
    pub delivery: String,
    /// Risk tier for this commit's delivery.
    pub risk: SecurityRiskLevel,
    /// Sorted boundaries applicable to this commit.
    #[serde(default)]
    pub boundaries: Vec<SecurityBoundary>,
    /// Attribution gap marker when this commit was unattributed/manual.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unattributed: Option<String>,
}

/// Frozen security scope attached to a [`super::CoverageBatch`] when risk
/// classification is active.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchSecurityScope {
    /// Highest risk level across all deliveries in the frozen batch.
    pub risk_level: SecurityRiskLevel,
    /// Sorted union of all affected boundaries across the frozen batch.
    #[serde(default)]
    pub affected_boundaries: Vec<SecurityBoundary>,
    /// Per-delivery risk classifications in batch order.
    #[serde(default)]
    pub deliveries: Vec<DeliveryRiskClassification>,
    /// Traceable per-commit coverage entries matching `batch.commits` in order.
    #[serde(default)]
    pub commits: Vec<CommitSecurityCoverage>,
}

/// Final decision recorded by a scoped security review.
///
/// Only [`Self::Clean`] and [`Self::FindingsRecorded`] certify coverage.
/// [`Self::Incomplete`], [`Self::Skipped`], and [`Self::Failed`] are explicit
/// non-certifying outcomes that settlement refuses so coverage never advances.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecurityReviewDecision {
    /// Every affected boundary was examined with supporting evidence;
    /// zero findings and zero unresolved gaps.
    Clean,
    /// Every affected boundary was examined with supporting evidence;
    /// findings were filed as private Orbit tasks.
    FindingsRecorded,
    /// Examination is incomplete or unresolved gaps remain; cannot advance security coverage.
    Incomplete,
    /// Review was skipped; cannot advance security coverage.
    Skipped,
    /// Review failed; cannot advance security coverage.
    Failed,
}

impl SecurityReviewDecision {
    /// Whether this decision is eligible to advance security coverage (subject to full validation).
    #[must_use]
    pub const fn advances_coverage(self) -> bool {
        matches!(self, Self::Clean | Self::FindingsRecorded)
    }
}

/// Verification outcome for one affected trust boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoundaryCheckStatus {
    /// Applicable security guarantee verified with supporting evidence; no finding.
    Verified,
    /// Security defect confirmed and filed as a durable private Orbit task.
    FindingFiled,
    /// Verification gap remains; prevents advancing security coverage.
    Gap,
}

/// Structured evidence for one affected trust boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundaryEvidence {
    /// The affected boundary examined.
    pub boundary: SecurityBoundary,
    /// Concrete security property or guarantee checked for this boundary.
    pub property: String,
    /// Changed paths (from the frozen `--no-renames` diff) reviewed for this boundary.
    pub examined_paths: Vec<String>,
    /// Supporting tests, commands, or source-evidence citations.
    pub supporting_evidence: Vec<String>,
    /// Outcome for this boundary.
    pub status: BoundaryCheckStatus,
}

/// Explicit unresolved security review gap.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecurityGap {
    /// Affected boundary carrying the unresolved gap.
    pub boundary: SecurityBoundary,
    /// Concrete description of the unverified scope (without disclosing private exploit details).
    pub description: String,
    /// Follow-up owner or private task ID tracking closure of the gap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_up_owner: Option<String>,
}

/// Scoped security review attestation embedded in [`super::CoverageEvidence`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecurityCoverageReport {
    /// Exact base revision (must match `CoverageEvidence::from_exclusive`).
    pub base: SourceRevision,
    /// Exact head revision (must match `CoverageEvidence::through_inclusive`).
    pub head: SourceRevision,
    /// Sorted affected boundaries matching the host-classified frozen batch.
    pub affected_boundaries: Vec<SecurityBoundary>,
    /// Per-boundary supporting evidence covering every affected boundary.
    pub boundary_evidence: Vec<BoundaryEvidence>,
    /// Explicit unresolved gaps; any non-empty gap prevents advancing security coverage.
    #[serde(default)]
    pub unresolved_gaps: Vec<SecurityGap>,
    /// Review decision; skipped, failed, or incomplete decisions never advance security coverage.
    pub decision: SecurityReviewDecision,
    /// Follow-up owners or private task IDs responsible for recorded findings (IDs/handles only).
    #[serde(default)]
    pub follow_up_owners: Vec<String>,
    /// Traceable per-commit security coverage matching `batch.commits`.
    #[serde(default)]
    pub commit_coverage: Vec<CommitSecurityCoverage>,
}

impl SecurityCoverageReport {
    /// Project a public-CI-safe status summary.
    ///
    /// Never emits finding text, rationales, gap descriptions, private task
    /// titles, or follow-up details, so private findings cannot leak into public CI.
    #[must_use]
    pub fn public_status(&self, finding_count: usize, covered: bool) -> PublicSecurityStatus {
        PublicSecurityStatus {
            base: self.base.clone(),
            head: self.head.clone(),
            affected_boundaries: self.affected_boundaries.clone(),
            decision: self.decision,
            covered,
            finding_count,
            unresolved_gap_count: self.unresolved_gaps.len(),
            commit_count: self.commit_coverage.len(),
        }
    }
}

/// Public-CI-safe projection of a scoped security review result.
///
/// Carries only revisions, affected boundary names, aggregate counts, and
/// coverage status — never private finding descriptions, exploit details,
/// task titles, or gap prose.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicSecurityStatus {
    pub base: SourceRevision,
    pub head: SourceRevision,
    pub affected_boundaries: Vec<SecurityBoundary>,
    pub decision: SecurityReviewDecision,
    pub covered: bool,
    pub finding_count: usize,
    pub unresolved_gap_count: usize,
    pub commit_count: usize,
}
