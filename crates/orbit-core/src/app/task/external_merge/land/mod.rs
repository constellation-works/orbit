//! Land a task's delivery pull request through one call.
//!
//! The call merges the task's one open delivery PR at the head it has just
//! judged, then settles the task from that merge. The forge's branch protection
//! decides whether it merges: there is no bypass. Every condition that would
//! leave a merged PR unable to settle is checked before the merge, and a PR that
//! already merged settles without another request, so a retry after a lost reply
//! never merges twice. The required-check evidence the merge was judged on is
//! recorded on the task with the merged pull request, head and merge commit,
//! so a retry whose first settlement read failed still settles that merge with
//! its checks proven.

mod check;
mod merge;
mod model;
mod preflight;

pub(crate) use check::incomplete_required_checks_reason;
pub(super) use check::required_checks_evidence;
pub(super) use merge::merge_delivery_pull_request;
pub(super) use model::{
    DeliveryMergeOutcome, DeliveryMergePin, LAND_TOOL_MERGE_STEP, OpenDelivery,
    ensure_delivery_target_branch, landing_refused, merge_not_sent,
};
pub use model::{TASK_LANDING_REFUSED, TaskPullRequestLanding};
pub use preflight::land_task_pull_request;
pub(super) use preflight::{
    anticipated_landing_evidence, open_delivery_pull_request, refuse_held_delivery,
};
pub(crate) use preflight::{open_recorded_pull_requests, preflight_handoff_landing};
