//! [ORB-26860] Adopting the completion's base-inherited refresh: once the
//! no-edit repair's rerun failed again and the head was refreshed to its
//! base tip, every poll adopts that refreshed head as the candidate only
//! after verifying it carries nothing but base commits.

use orbit_types::workflow::{PR_BASE_INHERITED_REFRESH_CAUSE, pr_base_update_reservations};

use super::poll_state::{DriveScope, RefreshState};
use crate::context::{RunLifecycle, RuntimeHostRunSettings};
use crate::executor::automation::vcs::checks::verify_refreshed_head_from_base;
use crate::executor::automation::vcs::pr::auto_fix::AutoFix;
use crate::executor::automation::vcs::pr_answers::DeliveryPin;
use crate::executor::automation::vcs::pr_answers::answers::PullRequestStatus;

/// Pin a moved head as the candidate when it is this pull request's
/// reserved base-inherited refresh of the pinned candidate and
/// [`verify_refreshed_head_from_base`] accepts it. Any other moved head
/// is left to the delivery identity checks, which refuse it.
pub(super) fn adopt_inherited_refresh<H>(
    scope: &DriveScope<'_, H>,
    auto_fix: &AutoFix,
    pin: &mut DeliveryPin,
    refresh: &mut RefreshState,
    status: &PullRequestStatus,
) where
    H: RunLifecycle + RuntimeHostRunSettings + ?Sized,
{
    if refresh.base_adopted {
        return;
    }
    let (Some(head), Some(candidate), Some(base_branch)) = (
        status.head_sha.as_deref(),
        pin.candidate_sha(),
        status.base_branch.as_deref(),
    ) else {
        return;
    };
    if head == candidate || !refresh_reserved(scope.host, auto_fix, scope.pr_number, candidate) {
        return;
    }
    if let Err(why) = verify_refreshed_head_from_base(
        &scope.host.run_settings().execution.delivery,
        scope.workspace(),
        candidate,
        head,
        base_branch,
        status.head_branch.as_deref(),
        scope.pr_number.parse().ok(),
    ) {
        tracing::warn!(
            pr_number = scope.pr_number,
            head,
            candidate,
            %why,
            "pr_complete: a moved head is not the reserved base-only refresh of the candidate"
        );
        return;
    }
    pin.adopt_refreshed_candidate(Some(head));
    refresh.base_adopted = true;
}

/// Whether a task this run watches reserved the base-inherited refresh of
/// `head` on this pull request. An unreadable history is no reservation.
fn refresh_reserved<H: RunLifecycle + ?Sized>(
    host: &H,
    auto_fix: &AutoFix,
    pr_number: &str,
    head: &str,
) -> bool {
    auto_fix.task_ids.iter().any(|task| {
        host.get_task_history(task)
            .ok()
            .and_then(|history| pr_base_update_reservations(&history).ok())
            .is_some_and(|rows| {
                rows.iter().any(|row| {
                    row.pr_number == pr_number
                        && row.head_sha == head
                        && row.evidence["cause"] == PR_BASE_INHERITED_REFRESH_CAUSE
                })
            })
    })
}
