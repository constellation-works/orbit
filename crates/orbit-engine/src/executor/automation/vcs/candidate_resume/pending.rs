//! Worktree-private pending claimed-resume state for recovering an interrupted
//! or failed owner history write after a candidate has already been applied.
//!
//! A bound claimed leaf applies its kept or landing-repair candidate onto a
//! clean checkout of `base_sha` and then records the proven resume on the
//! owner's task history. When that owner write fails transiently or returns an
//! unknown outcome, the checkout already holds the applied edits (or conflict
//! markers). Storing the applied checkout's exact `status` and tree snapshot
//! alongside the resume identity and computed [`Outcome`] in the worktree's
//! private Git directory lets a retry recover without re-applying over its own
//! dirty checkout, while still failing closed if the checkout or identity
//! changed.

use orbit_common::OrbitError;
use orbit_common::fs::io::atomic_write_private_bytes;
use orbit_store::contract::InterruptedReview;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

use super::{Candidate, Fresh, Outcome};
use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::git::{
    git_output, git_output_raw, git_path, working_tree_snapshot,
};

const PENDING_CLAIMED_RESUME_FILE: &str = "orbit-claimed-resume-pending.json";

const PENDING_CLAIMED_RESUME_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum PendingClaimedResumeKind {
    KeptCandidate,
    ClaimRepair,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct PendingClaimedResumeIdentity {
    kind: PendingClaimedResumeKind,
    run_id: String,
    task_id: String,
    base_sha: String,
    branch: String,
    head_sha: String,
    durable_ref: Option<String>,
    failed_step_id: String,
    source_run_id: Option<String>,
    source_claim_id: Option<String>,
    source_machine_id: Option<String>,
    landing_handoff_id: Option<String>,
    published: bool,
    pull_request: Option<String>,
    pull_request_head: Option<String>,
    landing_stop: Option<String>,
    interrupted_review: Option<InterruptedReview>,
}

impl PendingClaimedResumeIdentity {
    pub(super) fn for_candidate(
        kind: PendingClaimedResumeKind,
        run_id: &str,
        task_id: &str,
        base_sha: &str,
        candidate: &Candidate,
    ) -> Self {
        Self {
            kind,
            run_id: run_id.to_string(),
            task_id: task_id.to_string(),
            base_sha: base_sha.to_string(),
            branch: candidate.branch.clone(),
            head_sha: candidate.head_sha.clone(),
            durable_ref: candidate.durable_ref.clone(),
            failed_step_id: candidate.failed_step_id.clone(),
            source_run_id: candidate.run_id.clone(),
            source_claim_id: candidate.source_claim_id.clone(),
            source_machine_id: candidate.source_machine_id.clone(),
            landing_handoff_id: candidate.landing_handoff_id.clone(),
            published: candidate.published,
            pull_request: candidate.pull_request.clone(),
            pull_request_head: candidate.pull_request_head.clone(),
            landing_stop: candidate.landing_stop.clone(),
            interrupted_review: candidate.interrupted_review.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum PersistedOutcome {
    Fresh { code: String, detail: String },
    Repair { repair: Value },
}

impl PersistedOutcome {
    fn from_outcome(outcome: &Outcome) -> Option<Self> {
        match outcome {
            Outcome::Fresh(reason) => Some(Self::Fresh {
                code: reason.code.to_string(),
                detail: reason.detail.clone(),
            }),
            Outcome::Repair(repair) => Some(Self::Repair {
                repair: repair.clone(),
            }),
            Outcome::Carried | Outcome::Held => None,
        }
    }

    fn into_outcome(self) -> Option<Outcome> {
        match self {
            Self::Fresh { code, detail } => {
                let static_code = match code.as_str() {
                    "bundle" => "bundle",
                    "no_prior_run" => "no_prior_run",
                    "no_candidate" => "no_candidate",
                    "candidate_discarded" => "candidate_discarded",
                    "spec_unrecorded" => "spec_unrecorded",
                    "spec_changed" => "spec_changed",
                    "not_durable" => "not_durable",
                    "candidate_missing" => "candidate_missing",
                    "already_on_base" => "already_on_base",
                    _ => return None,
                };
                Some(Outcome::Fresh(Fresh::new(static_code, detail)))
            }
            Self::Repair { repair } => Some(Outcome::Repair(repair)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PendingClaimedResume {
    schema_version: u32,
    identity: PendingClaimedResumeIdentity,
    applied_tree: String,
    applied_status: String,
    outcome: PersistedOutcome,
}

/// Recover the previously applied outcome when this worktree holds a verified
/// pending claimed-resume record whose identity, `HEAD`, index/working-tree
/// status, and exact working-tree snapshot match the current checkout.
///
/// Any mismatch or unreadable record returns `Ok(None)` so the caller falls
/// through to normal `apply`, which refuses any unrelated dirty checkout.
pub(super) fn load_verified(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    expected: &PendingClaimedResumeIdentity,
) -> Result<Option<Outcome>, OrbitError> {
    let path = git_path(process_env, workspace_path, PENDING_CLAIMED_RESUME_FILE)?;
    let raw = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(_) => return Ok(None),
    };
    let Ok(record) = serde_json::from_slice::<PendingClaimedResume>(&raw) else {
        return Ok(None);
    };
    if record.schema_version != PENDING_CLAIMED_RESUME_SCHEMA_VERSION
        || record.identity != *expected
    {
        return Ok(None);
    }
    let head = git_output(process_env, workspace_path, &["rev-parse", "HEAD"])?;
    if head != expected.base_sha {
        return Ok(None);
    }
    let status = git_output_raw(
        process_env,
        workspace_path,
        &["status", "--porcelain=v1", "--untracked-files=all"],
    )?;
    if status != record.applied_status {
        return Ok(None);
    }
    let tree = working_tree_snapshot(process_env, workspace_path, None)?;
    if tree != record.applied_tree {
        return Ok(None);
    }
    Ok(record.outcome.into_outcome())
}

/// Atomically persist the applied checkout snapshot and computed outcome before
/// attempting the owner history write, so a transient or outcome-unknown write
/// error can recover on re-entry without failing on its own dirty checkout.
pub(super) fn save(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    identity: PendingClaimedResumeIdentity,
    outcome: &Outcome,
) -> Result<(), OrbitError> {
    let Some(persisted_outcome) = PersistedOutcome::from_outcome(outcome) else {
        return Ok(());
    };
    let applied_status = git_output_raw(
        process_env,
        workspace_path,
        &["status", "--porcelain=v1", "--untracked-files=all"],
    )?;
    let applied_tree = working_tree_snapshot(process_env, workspace_path, None)?;
    let record = PendingClaimedResume {
        schema_version: PENDING_CLAIMED_RESUME_SCHEMA_VERSION,
        identity,
        applied_tree,
        applied_status,
        outcome: persisted_outcome,
    };
    let bytes = serde_json::to_vec(&record).map_err(|error| {
        OrbitError::Execution(format!(
            "candidate_resume: encode pending resume record: {error}"
        ))
    })?;
    let path = git_path(process_env, workspace_path, PENDING_CLAIMED_RESUME_FILE)?;
    atomic_write_private_bytes(&path, &bytes).map_err(|error| {
        OrbitError::Io(format!(
            "candidate_resume: persist pending resume record '{}': {error}",
            path.display()
        ))
    })
}

/// Remove the worktree-private pending record once the owner history write and
/// any branch adoption have completed.
pub(super) fn clear(process_env: &dyn VcsEnvironment, workspace_path: &Path) {
    let Ok(path) = git_path(process_env, workspace_path, PENDING_CLAIMED_RESUME_FILE) else {
        return;
    };
    if let Err(error) = std::fs::remove_file(&path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(
            path = %path.display(),
            %error,
            "candidate_resume: failed to remove pending claimed resume record"
        );
    }
}
