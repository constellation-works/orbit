//! Local ancestry diagnosis appended to a blocked completion refusal.

use serde_json::Value;
use std::path::Path;

use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::freshness::branch_freshness_against_ref;
use crate::executor::automation::vcs::git::{
    base_sync_mode_from_input, commit_sha, resolve_worktree_start_point,
};
use crate::executor::automation::vcs::pr_answers::DeliveryPin;

/// Report measured local ancestry beside a blocked completion.
///
/// Local candidate/base ancestry alone does not establish which merge
/// commit CI tested: a branch can stay behind while CI tests a merge
/// with the current base, and checks can be rerun. Without CI run or
/// tested merge-commit provenance, this note states only the measured
/// ancestry and that uncertainty. The answer is best effort: it needs a
/// readable local checkout, and a refusal is never withheld because the
/// diagnosis was unavailable.
pub(super) fn base_advance_note(
    pin: &DeliveryPin,
    process_env: &dyn VcsEnvironment,
    input: &Value,
    workspace_path: &str,
) -> Option<String> {
    let (candidate_sha, base) = (pin.candidate_sha()?, pin.base()?);
    let workspace = Path::new(workspace_path);
    let base_ref = resolve_worktree_start_point(
        process_env,
        workspace,
        base,
        base_sync_mode_from_input(input).ok()?,
    )
    .ok()?;
    let base_sha = commit_sha(process_env, workspace, &base_ref).ok()?;
    let freshness =
        branch_freshness_against_ref(process_env, workspace, candidate_sha, &base_ref, &base_sha)
            .ok()?;

    Some(if freshness.commits_behind == 0 {
        format!(
            " The published candidate {candidate_sha} is current with base '{base}' \
             ({base_sha}) as measured locally; no CI run or tested merge-commit \
             provenance was read, so this alone does not establish which merge CI tested."
        )
    } else {
        format!(
            " The published candidate {candidate_sha} is {} commits behind base '{base}' \
             ({base_sha}) as measured locally; no CI run or tested merge-commit \
             provenance was read, so this alone does not establish that red required \
             checks ran against a stale merge ref.",
            freshness.commits_behind
        )
    })
}
