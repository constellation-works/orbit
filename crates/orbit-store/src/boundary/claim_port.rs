//! Claim operations supplied when a partition opens, including for journal replay.

use orbit_common::OrbitError;

use super::{TaskCommitBoundary, TaskCommitIntent};
use crate::contract::{ClaimCommitEffects, ClaimEvidence, ClaimRun, TaskCoordinationRow};
use crate::repository::task_bundle::TaskBundleV2;

type PrepareClaimEvidence = fn(
    &TaskCommitBoundary,
    intent: &mut TaskCommitIntent,
    bundle: &TaskBundleV2,
    evidence: &ClaimEvidence,
    binding: Option<&ClaimRun>,
    actor: &str,
    effects: &ClaimCommitEffects,
) -> Result<(), OrbitError>;

type StampFailureRevision = fn(
    &TaskCommitBoundary,
    status_event: Option<&str>,
    rows: &mut [TaskCoordinationRow],
    bundle: &TaskBundleV2,
    intent: &TaskCommitIntent,
) -> Result<(), OrbitError>;

pub(crate) struct CommitChecks {
    pub(crate) refuse_unscoped_claim_write:
        fn(&TaskCommitBoundary, id: &str) -> Result<(), OrbitError>,
    pub(crate) prepare_claim_evidence: PrepareClaimEvidence,
    pub(crate) stamp_failure_revision: StampFailureRevision,
    pub(crate) apply_claim_evidence:
        fn(&TaskCommitBoundary, intent: &TaskCommitIntent) -> Result<(), OrbitError>,
}
