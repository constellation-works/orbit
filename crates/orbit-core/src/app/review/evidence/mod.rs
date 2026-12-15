//! Hold external checks without accepting a candidate or blocking for repairs.

mod deferral;
mod hold;
mod resume;

use orbit_automation::review::{
    ValidationContext, combined_task_meaning_digest, same_host_command, task_meaning_digest,
    validation_evidence,
};
use orbit_common::OrbitError;
use orbit_types::record::OrbitEvent;
use orbit_types::task::{
    ArtifactWriter, DecisionBinding, DecisionGate, DecisionRequestState, Task, TaskStatus,
    canonical_artifact_path, validate_relative_artifact_path,
};
use orbit_types::workflow::automation::SourceRevision;
use orbit_types::workflow::{
    BUBBLEWRAP_DEFERRAL_PREFIX, EvidenceHostOs, FindingDisposition, HostSandboxCommand,
    LEGACY_BUBBLEWRAP_DEFERRAL_PREFIX, PS_DENIED_DEFERRAL_PREFIX, REVIEW_EVIDENCE_FINDINGS_EVENT,
    REVIEW_EVIDENCE_HOLD_ARTIFACT, REVIEW_EVIDENCE_RECEIVED_EVENT, REVIEW_GATE_ARTIFACT,
    ReviewCertificate, ReviewEvidenceCarried, ReviewEvidenceHold, ReviewEvidenceKind,
    ReviewEvidenceRequirement, ReviewEvidenceRerequestReason, ReviewExternalEvidence,
    ReviewGateHistoryEvent, ReviewGateHistoryNote, ReviewValidation, ReviewVerdict,
    SEATBELT_DEFERRAL_PREFIX, ValidationOutcome, ValidationRole, is_reserved_review_artifact,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

use super::cargo_target::CargoOwners;
use crate::app::task;
use crate::app::task::TaskRecordUpdateParams;
use crate::app::task::TaskRecords;
use crate::app::task::{OwnerQuestionEvidence, TaskReviewPort};
use crate::runtime::Run;
use crate::runtime::Stored;

pub(crate) use deferral::*;
pub(super) use hold::evidence_artifact_path;
pub(crate) use hold::*;
pub(crate) use resume::*;

/// Repository-owned scheduling wrapper prefixes that execute their trailing
/// command verbatim after `--` without altering Cargo targets or build flags.
const BUILD_BUDGET_WRAPPERS: [&str; 2] = ["scripts/build-budget.py", "./scripts/build-budget.py"];

/// The escalation prefix a reviewer uses when an incomplete report also asks
/// the owner to decide something settlement must not answer by accepting.
/// A sandbox-gap sentence without this prefix stays an evidence-only hold.
pub(crate) const OWNER_DECISION_MARKER: &str = "Owner decision:";
