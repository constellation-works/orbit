//! Settle a task to `done` when its delivery PR merged outside Orbit.
//!
//! An operator who merges a task's delivery PR on the forge lands the task's
//! work. The owning completion worker can record the merge while it runs;
//! an owner pass can settle a verified merge after the worker stops. Walking
//! a stranded task through the lifecycle by hand meant a
//! `blocked → in-progress` write that the footprint guard on starting work
//! refuses while another task's claim overlaps it, although nothing will
//! start. This is the reverse of [`pr_closure`](crate::app::task::pr_closure): there a
//! terminal task closes its PRs, here a task follows its merged PR.
//!
//! A task settles when all of these hold:
//! - it is `blocked`, `in-progress` or `review`, or a `backlog` task whose
//!   current delivery was preserved by a requeue (only that PR settles it).
//!   For a retained owner publication, the merge must match its exact
//!   published head, PR and landing branch;
//! - no run or unsettled claim of its own is live, and no live `run auto`
//!   leaf carries it: that run lands or fails the task itself;
//! - one of its delivery PRs is merged into the task's target branch;
//! - it owes no acceptance criterion after deploy that an operator has not
//!   recorded met.
//!
//! A native completion worker can offer its pinned PR for manual landing
//! during a check wait, while keeping completion authority. An interrupted
//! worker goes through normal orphan cleanup. Its merge must match its
//! authenticated head (or a verified clean base refresh) and target branch.
//!
//! One unsettled claim does not stand in the way: a `handed_off` claim whose
//! completion authority an operator revoked. Nothing will land that handoff,
//! and the revocation cannot be undone, so its task would otherwise stay in
//! `review` for good. It settles when no landing attempt is dispatched for
//! the handoff, no merge intent is unresolved, and the merged PR is exactly
//! the handoff's candidate PR, merged into its landing branch. Every other
//! claim still refuses: a `claimed`, `running` or `repair_pending` one, and a
//! handoff that awaits approval or is authorized, which approval or the
//! owner's landing job completes.
//!
//! A stopped native completion run's authenticated publication pins the PR
//! number and URL, head branch and commit, and target branch. It can settle
//! without a separate forge login lookup; a successor publication or accepted
//! review replacement settles on the verified merged head and target branch,
//! moving any still-owed criteria to a follow-up task.
//! The PR may have merged at the review's authenticated final candidate or at a base refresh of
//! either that candidate or the published head (such as a branch update):
//! a first-parent chain of clean two-parent merges whose other sides were
//! already on the target branch before this merge, with the merge commit's
//! tree exactly that head merged onto the target. The merged head is then the
//! delivered candidate, and the landing note names both heads. A merged head
//! carrying any other commit does not settle the task. Otherwise a recorded delivery PR
//! is matched as the closure matches it: its head branch is
//! `orbit/<TASK-ID>-…`, its body names the task, and it was authored by a
//! delivery identity (`pr.delivery_authors`, else the login this machine's
//! forge credentials act as), or it is the delivery PR of a follower handoff
//! this owner accepted, or a PR preserved with a released or failed claim's
//! candidate. A claim PR targets its accepted handoff's landing branch, or
//! the landing branch in its original admission receipt. Other PRs target
//! the base branch the task's delivery run was submitted against, else the
//! workspace base branch.
//!
//! A pull request opened by hand carries none of those proofs, so it
//! settles a task only through a link ([`manual_link`]): a task
//! update stating `delivery_pr` and `delivery_head` records the workspace,
//! repository, pull request, exact head, base, run lineage and the writer's
//! authority in history. A caller holding operator capability writes it (the
//! operator's own command, or a session the operator served with operator
//! authority), or, where the host setting allows, an identified agent
//! session, whose link is held to more ([`session_link`]); never over a
//! delivery Orbit recorded, and only for a pull request into the task's own
//! delivery branch. The sweep and the
//! targeted settlement then require the linked pull request merged at
//! exactly that head into that base and a link that still stands (same
//! repository, run, delivery branch and task contract, never shelved
//! since); a session's link must also have been written while the pull
//! request was open, and any still-owed criteria move to a follow-up task.
//! A link is no review. The link is read for settlement only: landing,
//! refresh and closure never act on the linked pull request.
//!
//! The write is Orbit's own: `done` with a landing note naming the PR, its
//! merge time and commit, recorded in history as
//! [`crate::app::task::EXTERNAL_MERGE_SETTLED_EVENT`]. It starts no
//! execution, so no footprint guard applies to it. A task with an
//! execution claim of its own is still refused by the store, except through
//! the claim journal: a revoked handoff's settlement is one owner store write
//! that ends the claim `revoked` and moves the task `review → done` together,
//! so a crash cannot leave one without the other. It grants no completion
//! authorization, records no merge intent or landing attempt, and leaves the
//! revoked landing request revoked.
//!
//! An operator-recovered claim has already ended as `revoked`. When its
//! refused handoff recorded no PR, the explicit rescued-delivery route accepts
//! the claim, PR number and operator-reported original head. It verifies the
//! original admission and the merged PR's task identity, author and landing
//! branch, then settles the task under its write lock, retaining the ended
//! claim and recording both heads. See [`settle_recovered_claim_merge`].
//!
//! Entry points run it. Each `orbit run auto` admission pass settles from
//! one listing of the most recently merged PRs, and reads the forge only when
//! a candidate task has a PR to match. Each scheduler clock tick
//! (`orbit clock tick`) runs the same owner pass for every
//! registered, active owner workspace, so a merged task settles with no drain
//! running. `orbit task settle-merged <id>` reads the task's own PRs one by
//! one, so a merge older than that listing settles too.
//!
//! The same tick also finishes a delivery nobody is left to merge: an
//! authorised (`completion: done`) run that held or ended with its PR open, once
//! the checks pass ([`auto_land`], ORB-25966). A stop it cannot clear that
//! has stood thirty minutes raises one decision request for the operator
//! ([`landing_stop`]).
//!
//! `orbit.workflow.land` merges the delivery PR of a task in `review` and then
//! settles it here ([`land`]), so a landing and an observed merge complete a
//! task the same way.

mod auto_land;
mod base_ci_scope;
mod candidate;
mod close_refusal;
mod entry;
mod follow_up;
mod handoff;
mod interrupted;
mod land;
mod landing_stop;
mod manual_link;
mod merge_audit;
mod merge_base;
mod model;
pub(crate) mod owner_approval;
mod persistence;
mod refresh;
mod refusal;
mod refusal_log;
mod rescued;
mod session_link;
mod waiting;

use crate::runtime::task_pr_forge::MergedPullRequest;
use candidate::{RevokedHandoff, names_delivery};
use model::SETTLEABLE_STATUSES;
use refusal::refused;

pub use auto_land::land_completion_authorized_tasks;
pub(crate) use candidate::{delivery_target_branch, operator_approved, recorded_pull_requests};
pub(crate) use close_refusal::{
    ObservedHandoffMerge, foreign_claim_close_refusal, observe_foreign_handoff_merge,
};
pub(crate) use entry::settle_externally_merged_task_as;
pub use entry::{settle_externally_merged_task, settle_externally_merged_tasks};
pub use land::land_task_pull_request;
pub(crate) use land::{
    incomplete_required_checks_reason, open_recorded_pull_requests, preflight_handoff_landing,
};
pub(crate) use landing_stop::{LandingStops, STALLED_REVIEW_AFTER};
pub use manual_link::ManualDeliveryBind;
pub(crate) use manual_link::{
    LINKABLE_STATUSES, ObservedManualDelivery, ensure_link_update_keeps_its_terms,
    is_operator_link, linked_delivery_head, links_a_delivery, managed_delivery,
    manual_delivery_link_entry, observe_manual_delivery,
};
pub(super) use manual_link::{linked_manual_pull_request, pull_request_repository};
pub(crate) use merge_audit::{
    PullRequestMerge, PullRequestMergeAttribution, audited_forge_merge, audited_private_vcs_merge,
    clear_delivery_merge,
};
pub(crate) use merge_base::confirm_forge_merge_base;
pub use model::ExternalMergeSettlement;
pub use model::ExternalMergeSettlementProfile;
pub(crate) use persistence::{
    check_verified_close, close_owner_merged_handoff, verify_owner_handoff_merge,
};
pub use refresh::refresh_task_pull_request;
pub(crate) use refresh::{
    audited_delivery_refreshes, refresh_held_delivery_pull_request,
    refresh_run_delivery_pull_request,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use refusal::{MergeSettlementRefusal, MergeSettlementRefusalCode};
pub(crate) use refusal::{current_merge_settlement_refusal, inspect_pull_request_command};
pub use rescued::settle_recovered_claim_merge;
pub(crate) use waiting::{manual_merge_pending, offer_completion_wait, pending_operator_merge};

#[cfg(feature = "test-support")]
pub use auto_land::{LANDING_FOLLOW_UP_EVENT, LandingFollowUp};
#[cfg(feature = "test-support")]
pub use landing_stop::{LANDING_STOP_ASKED_EVENT, LANDING_STOP_DECISION_TAG, LandingStopAsked};
#[cfg(feature = "test-support")]
pub use refusal::{
    MERGE_SETTLEMENT_REFUSED_EVENT, MergeSettlementRefusal, MergeSettlementRefusalCode,
};
