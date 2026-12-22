//! The base a delivery merge was judged on, reread immediately before the
//! merge is sent.
//!
//! GitHub conditions a merge only on the head sha. A pull request retargeted
//! to another base, a base whose tip advanced, or a base whose required-check
//! policy changed after the blockers read would otherwise merge on evidence
//! that no longer describes it. The reread narrows that window to the
//! seconds between it and the merge request, which GitHub offers no base
//! condition to close.

use orbit_types::workflow::DeliveryRefusal;
use std::path::Path;

use crate::runtime::task_pr_forge::{PullRequestBlockers, TaskPrForge};

/// Reread pull request `number`'s blockers, confirm that its base branch, tip
/// and required-check policy are those `judged` recorded, and return the fresh
/// blockers so the caller rechecks current checks and head and records
/// evidence from them. Any change, a failed reread, or a verdict without that
/// evidence refuses with the reason; no merge may be sent then.
pub(crate) fn confirm_forge_merge_base(
    forge: &dyn TaskPrForge,
    repo_root: &Path,
    number: u64,
    judged: &PullRequestBlockers,
) -> Result<PullRequestBlockers, String> {
    let code = DeliveryRefusal::EvidenceStale.error_code();
    let stale = |why: String| format!("{code}: pull request #{number} {why}; no merge was sent");
    let Some(before) = judged.merge_base.as_ref() else {
        return Err(stale(
            "was judged without its base tip and complete required-check policy".to_string(),
        ));
    };
    let now = match forge.pull_request_blockers(repo_root, number) {
        Ok(Some(now)) => now,
        Ok(None) => return Err(stale("is no longer open".to_string())),
        Err(error) => {
            return Err(stale(format!(
                "could not have its base reread before the merge ({error})"
            )));
        }
    };
    let Some(after) = now.merge_base.as_ref() else {
        return Err(stale(
            "did not report its base tip and complete required-check policy before the merge"
                .to_string(),
        ));
    };
    if after.base_branch != before.base_branch {
        return Err(stale(format!(
            "now targets base '{}', not '{}' as its blockers read",
            after.base_branch, before.base_branch
        )));
    }
    if after.base_sha != before.base_sha {
        return Err(stale(format!(
            "base '{}' moved from {} to {} since its blockers were read",
            before.base_branch, before.base_sha, after.base_sha
        )));
    }
    if after.required_gates != before.required_gates {
        return Err(stale(format!(
            "base '{}' changed its required-check policy since its blockers were read",
            before.base_branch
        )));
    }
    Ok(now)
}
