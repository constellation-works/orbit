//! [ORB-11982] Adopting an out-of-run, Orbit-audited refresh of the pinned
//! candidate: the exact first-parent history must prove the published head
//! gained only clean base merges, each with its own successful audit.

use std::path::Path;

use super::poll::state::{DriveScope, RefreshState};
use crate::context::ReviewGate;
use crate::context::RuntimeHostRunSettings;
use crate::executor::automation::vcs::checks::verify_refreshed_head_from_base;
use crate::executor::automation::vcs::git::git_output;
use crate::executor::automation::vcs::pr_answers::DeliveryPin;
use crate::executor::automation::vcs::pr_answers::answer::PullRequestStatus;

/// Accept an out-of-run refresh only when the exact first-parent path
/// matches successful Orbit refreshes of this task and PR.
pub(super) fn adopt_audited_refresh<H>(
    scope: &DriveScope<'_, H>,
    pin: &mut DeliveryPin,
    refresh: &mut RefreshState,
    status: &PullRequestStatus,
) where
    H: ReviewGate + RuntimeHostRunSettings + ?Sized,
{
    let pr_number = scope.pr_number;
    let (Some(head), Some(candidate), Some(head_branch), Some(base_branch), Ok(number)) = (
        status.head_sha.as_deref(),
        pin.candidate_sha(),
        pin.head(),
        pin.base(),
        pr_number.parse::<u64>(),
    ) else {
        return;
    };
    if refresh.base_adopted
        || head == candidate
        || status.number != Some(number)
        || status.head_branch.as_deref() != Some(head_branch)
        || status.base_branch.as_deref() != Some(base_branch)
        || scope
            .reviewed_head_sha
            .as_deref()
            .is_some_and(|reviewed| reviewed != candidate)
    {
        return;
    }
    let workspace = Path::new(scope.workspace_path);
    for task_id in scope.task_ids {
        let audited = match scope.host.audited_delivery_refreshes(
            task_id,
            pr_number,
            head_branch,
            base_branch,
            candidate,
            head,
        ) {
            Ok(audited) if audited.is_empty() => continue,
            Ok(audited) => audited,
            Err(error) => {
                tracing::warn!(pr_number, %error, "could not read PR refresh audit");
                continue;
            }
        };
        if let Err(why) = verify_refreshed_head_from_base(
            &scope.host.run_settings().execution.delivery,
            workspace,
            candidate,
            head,
            base_branch,
            Some(head_branch),
            Some(number),
        ) {
            tracing::warn!(pr_number, %why, "PR head is not a clean base refresh");
            return;
        }
        // The graph proof alone allows a chain of clean merges. Each
        // commit in that chain must also have its own successful audit.
        let range = format!("{candidate}..{head}");
        match git_output(
            &scope.host.run_settings().execution.delivery,
            workspace,
            &["rev-list", "--first-parent", &range],
        ) {
            Ok(history) if history.lines().eq(audited.iter().map(String::as_str)) => {
                pin.adopt_refreshed_candidate(Some(head));
                refresh.base_adopted = true;
                refresh.audited_adopted = true;
                refresh.base_candidate = None;
                return;
            }
            Ok(_) => tracing::warn!(
                pr_number,
                "PR head does not match its audited clean base refreshes"
            ),
            Err(error) => {
                tracing::warn!(pr_number, %error, "could not read PR refresh history");
                return;
            }
        }
    }
}
