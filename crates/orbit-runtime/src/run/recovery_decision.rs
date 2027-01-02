//! Durable step-recovery decisions [ORB-14152].
//!
//! A `step_failure_recovery` invocation decides whether the executor makes its
//! single post-recovery attempt, or declares an external blocker
//! [ORB-14268], by writing a small JSON file, not by what its final response
//! says. Before dispatch the host allocates the file's path
//! under the assigned worktree's run-local scratch directory
//! (`.orbit/tmp/step-recovery/`), which the recovery leaf's sandbox already
//! makes writable, and binds it to the run, failed step, failed attempt and a
//! fresh nonce. After the invocation completes the host reads the file back
//! without following links and accepts it only when every binding matches.
//!
//! The file is evidence the leaf authored, so its location confers no
//! authority of its own. What makes it this invocation's decision is the
//! nonce: it exists only in the engine's memory and the leaf's input, so
//! nothing written before the allocation, or for another invocation, can
//! carry it.

use orbit_common::OrbitError;
use orbit_common::fs::recovery_slot::{self, SlotError};
use orbit_common::security::token;
use orbit_engine::{
    STEP_RECOVERY_DECISION_SCHEMA_VERSION, StepRecoveryDecisionRead, StepRecoveryDecisionRequest,
    StepRecoveryDecisionSlot, StepRecoveryVerdict,
};
use serde::Deserialize;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Directories from the worktree root to the slot directory.
const SLOT_COMPONENTS: [&str; 3] = [".orbit", "tmp", "step-recovery"];

/// A decision is a handful of short fields; anything larger is not one.
const MAX_DECISION_BYTES: u64 = 16 * 1024;

/// The file a recovery invocation writes. Unknown fields are refused so a
/// near-miss shape fails closed instead of being half-read.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionFile {
    schema_version: u32,
    run_id: String,
    failed_step_id: String,
    attempt: u32,
    nonce: String,
    decision: Verdict,
    #[serde(default)]
    reason: Option<String>,
    /// `{kind, evidence}` for an `external_blocker` decision [ORB-14268].
    #[serde(default)]
    blocker: Option<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Verdict {
    Retry,
    NotRecovered,
    ExternalBlocker,
}

/// Allocate a fresh decision path for one recovery invocation.
///
/// The slot directory is created one component at a time beneath the
/// canonical worktree root, and a component that exists as a link or a
/// non-directory is refused rather than followed, so the slot cannot be
/// redirected out of the worktree.
pub fn allocate(
    request: &StepRecoveryDecisionRequest,
) -> Result<StepRecoveryDecisionSlot, OrbitError> {
    let requested = Path::new(&request.workspace_path);
    if !requested.is_absolute() {
        return Err(OrbitError::InvalidInput(format!(
            "step-recovery decision needs an absolute worktree path, got '{}'",
            request.workspace_path
        )));
    }
    let workspace_root = fs::canonicalize(requested).map_err(|error| {
        OrbitError::Io(format!(
            "resolve step-recovery worktree '{}': {error}",
            requested.display()
        ))
    })?;
    if !workspace_root.is_dir() {
        return Err(OrbitError::InvalidInput(format!(
            "step-recovery worktree '{}' is not a directory",
            workspace_root.display()
        )));
    }
    let dir =
        recovery_slot::create_dir(&workspace_root, &SLOT_COMPONENTS).map_err(
            |error| match error {
                orbit_common::fs::io::PrivateDirError::Io { .. } => {
                    OrbitError::Io(error.to_string())
                }
                orbit_common::fs::io::PrivateDirError::Symlink { ref path }
                | orbit_common::fs::io::PrivateDirError::NotDirectory { ref path } => {
                    OrbitError::InvalidInput(format!(
                        "step-recovery slot directory '{}' is a link or not a directory",
                        path.display()
                    ))
                }
                orbit_common::fs::io::PrivateDirError::ForeignOwner { .. } => {
                    OrbitError::InvalidInput(error.to_string())
                }
            },
        )?;
    let nonce = fresh_nonce()?;
    let path = dir.join(recovery_slot::file_name(
        &request.run_id,
        &request.failed_step_id,
        request.attempt.into(),
        &nonce,
    ));
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Ok(_) => {
            return Err(OrbitError::Io(format!(
                "step-recovery decision path '{}' already exists",
                path.display()
            )));
        }
        Err(error) => {
            return Err(OrbitError::Io(format!(
                "inspect step-recovery decision path '{}': {error}",
                path.display()
            )));
        }
    }
    Ok(StepRecoveryDecisionSlot {
        run_id: request.run_id.clone(),
        failed_step_id: request.failed_step_id.clone(),
        attempt: request.attempt,
        nonce,
        workspace_root,
        path,
    })
}

/// Read back and verify the decision written to `slot`.
///
/// `Ok(Absent)` only when the slot directory is intact and nothing is at the
/// path. A link anywhere on the path, a non-regular or oversized file, an
/// unparseable body, or a binding for another invocation is `Invalid`. An I/O
/// failure is an error, never a decision.
pub fn read(slot: &StepRecoveryDecisionSlot) -> Result<StepRecoveryDecisionRead, OrbitError> {
    let invalid = |diagnostic: String| Ok(StepRecoveryDecisionRead::Invalid { diagnostic });
    let expected_dir = slot_dir(&slot.workspace_root);
    if slot.path.parent() != Some(expected_dir.as_path()) {
        return invalid(format!(
            "decision path '{}' is not in the slot directory '{}'",
            slot.path.display(),
            expected_dir.display()
        ));
    }
    let bytes = match recovery_slot::read(
        &slot.workspace_root,
        &SLOT_COMPONENTS,
        &slot.path,
        MAX_DECISION_BYTES,
    ) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Ok(StepRecoveryDecisionRead::Absent),
        Err(SlotError::Refused(reason)) => {
            return invalid(reason.replace("the slot", "the decision"));
        }
        Err(SlotError::Io(reason)) => return Err(OrbitError::Io(reason)),
    };
    if bytes.ends_with(b"\\n") {
        return invalid("the decision ends with a literal backslash-n suffix".to_string());
    }
    let decision: DecisionFile = match serde_json::from_slice(&bytes) {
        Ok(decision) => decision,
        Err(error) => return invalid(format!("the decision is malformed: {error}")),
    };
    if decision.schema_version != STEP_RECOVERY_DECISION_SCHEMA_VERSION {
        return invalid(format!(
            "unsupported decision schema_version {}",
            decision.schema_version
        ));
    }
    for (field, matches) in [
        ("run_id", decision.run_id == slot.run_id),
        (
            "failed_step_id",
            decision.failed_step_id == slot.failed_step_id,
        ),
        ("attempt", decision.attempt == slot.attempt),
        ("nonce", decision.nonce == slot.nonce),
    ] {
        if !matches {
            return invalid(format!(
                "the decision's {field} does not name this recovery invocation"
            ));
        }
    }
    // A blocker is the `external_blocker` verdict's payload and nothing
    // else's; a malformed one is not a decision at all.
    let blocker = match (&decision.decision, decision.blocker) {
        (Verdict::ExternalBlocker, Some(blocker)) => {
            match orbit_types::workflow::agent_blocker_from_output(
                &serde_json::json!({ "blocker": blocker }),
            ) {
                Some(blocker) => Some(blocker),
                None => {
                    return invalid(
                        "the decision's blocker needs a kind token and non-empty evidence"
                            .to_string(),
                    );
                }
            }
        }
        (Verdict::ExternalBlocker, None) => {
            return invalid("an external_blocker decision needs a blocker".to_string());
        }
        (_, Some(_)) => {
            return invalid("only an external_blocker decision carries a blocker".to_string());
        }
        (_, None) => None,
    };
    Ok(StepRecoveryDecisionRead::Verified {
        verdict: match decision.decision {
            Verdict::Retry => StepRecoveryVerdict::Retry,
            Verdict::NotRecovered => StepRecoveryVerdict::NotRecovered,
            Verdict::ExternalBlocker => StepRecoveryVerdict::ExternalBlocker,
        },
        reason: decision.reason.filter(|reason| !reason.trim().is_empty()),
        blocker,
    })
}

fn fresh_nonce() -> Result<String, OrbitError> {
    token::random_hex(16)
}

/// The slot directory beneath a worktree root.
fn slot_dir(workspace_root: &Path) -> PathBuf {
    SLOT_COMPONENTS
        .iter()
        .fold(workspace_root.to_path_buf(), |dir, component| {
            dir.join(component)
        })
}
