//! The answer to a settlement held on an older report that owes `base_ci`
//! without saying which proof (`scope_missing`).
//!
//! Orbit does not guess the scope from the report's reason text and settles
//! nothing on base CI. It shows an operator the base CI runs on the merge
//! commit and names the existing command that accepts the shortfall.

use orbit_common::OrbitError;
use orbit_engine::HandoffHeadVerificationError;
use orbit_types::task::TaskStatus;
use orbit_types::workflow::UnmetCriteriaReport;

use super::candidate::RevokedHandoff;
use super::handoff::verify_merged_handoff;
use super::refusal::{MergeSettlementRefusalCode, SweepMergeError, reason, refused};
use crate::app::task;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::task_pr_forge::MergedPullRequest;

/// The criteria of `task_id`'s current report that owe `base_ci` without a
/// scope and still hold. Empty when the history or report is unreadable: the
/// hold then says so.
pub(super) fn criteria_missing_scope(rt: &Stored, task_id: &str) -> Vec<usize> {
    task::get_task_history(rt, task_id)
        .ok()
        .and_then(|history| UnmetCriteriaReport::current_unmet(&history).ok().flatten())
        .map(|report| {
            report
                .criteria
                .iter()
                .filter(|entry| entry.lacks_base_ci_proof())
                .map(|entry| entry.criterion)
                .collect()
        })
        .unwrap_or_default()
}

/// `error` as the operator's answer. An unmet-criteria hold on a report whose
/// base CI scope is missing gains `scope_missing`, the base CI runs on
/// `landing`'s merge commit and the next command; any other error is returned
/// as it was. A stopped handoff's merged head is verified before base CI is
/// read. Fetches, so never call it under a task's write lock.
pub(super) fn explain_missing_scope(
    rt: &Run,
    task_id: &str,
    revoked: Option<&RevokedHandoff>,
    landing: &MergedPullRequest,
    error: SweepMergeError,
) -> OrbitError {
    let held = matches!(
        &error,
        SweepMergeError::Refused { refusal, .. }
            if refusal.code == MergeSettlementRefusalCode::UnmetCriteriaHeld
    );
    let error = error.into_error();
    if !held {
        return error;
    }
    let criteria = criteria_missing_scope(rt.stored(), task_id);
    if criteria.is_empty() {
        return error;
    }
    if let Some(candidate) = revoked.and_then(|revoked| revoked.candidate.as_ref())
        && let Err(unverified) = verify_merged_handoff(rt, candidate, landing)
    {
        return match unverified {
            HandoffHeadVerificationError::Mismatch(reason) => refused(
                task_id,
                &format!(
                    "{}: the merge does not verify the accepted handoff: provider base update refused: {reason}",
                    MergeSettlementRefusalCode::UnverifiedMergedHead.as_str()
                ),
            ),
            HandoffHeadVerificationError::Failed(error) => error,
        };
    }
    let next = if revoked.is_some() {
        "accept the shortfall with the `orbit task recover-claim` command above".to_string()
    } else if task::get_task(rt.stored(), task_id)
        .is_ok_and(|task| task.status == TaskStatus::Review)
    {
        format!("accept the shortfall with `orbit task update {task_id} --approve`")
    } else {
        "follow the steps above; approval applies only to a review task".to_string()
    };
    let criteria = criteria
        .iter()
        .map(|criterion| format!("criterion {criterion}"))
        .collect::<Vec<_>>()
        .join(", ");
    OrbitError::InvalidInput(format!(
        "{}. scope_missing: the report owes {criteria} to base_ci without naming the proof it \
         needs, so Orbit cannot settle it from base CI. {}. If that evidence is enough, {next}",
        reason(error),
        base_ci_summary(rt, landing),
    ))
}

/// One sentence naming each base CI run on the merge commit and its result.
fn base_ci_summary(rt: &Run, landing: &MergedPullRequest) -> String {
    let commit = &landing.merge_commit;
    let runs = rt.host().task_pr_forge().base_ci_runs(
        &rt.base().paths().repo_root,
        commit,
        &landing.base_branch,
    );
    match runs {
        Ok(Some(runs)) if runs.is_empty() => format!("No base CI run was found on {commit}"),
        Ok(Some(runs)) => format!(
            "Base CI on {commit}: {}",
            runs.iter()
                .map(|run| {
                    let attempt = run
                        .attempt
                        .map(|attempt| format!(" attempt {attempt}"))
                        .unwrap_or_default();
                    format!(
                        "{} {} (run {}{attempt}, {})",
                        run.workflow, run.result, run.run_id, run.event
                    )
                })
                .collect::<Vec<_>>()
                .join("; ")
        ),
        Ok(None) => format!("This forge cannot list the base CI runs on {commit}"),
        Err(error) => format!("The base CI runs on {commit} could not be read: {error}"),
    }
}
