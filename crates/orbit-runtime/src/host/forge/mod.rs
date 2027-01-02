//! The forge a task's terminal decision closes Orbit-authored PRs through.
//!
//! When a task lands, is rejected or is archived, Core closes the delivery
//! and `[BLOCKED]` PRs Orbit opened for it (`app::task::pr_closure`),
//! and an owner drain checks a dead delivery leaf's PR is still open before
//! it adopts the leaf. When an operator merges a task's delivery PR outside
//! Orbit, Core settles the task from that merge
//! (`app::task::external_merge`). The blocked-task triage re-requests
//! the failed checks on a blocked task's PR head. Those policies only need a few
//! forge operations, so they reach them through [`TaskPrForge`] rather than
//! the `gh` CLI directly: production uses [`GhTaskPrForge`], and fixtures
//! inject a fake forge. A resident holding the merge right lands a task's
//! delivery PR through it (`app::task::external_merge`). No operation
//! deletes a branch.

mod audited;
mod branch_policy;
mod bubblewrap_coverage;
mod forge_type;
mod gh;
mod merged_check;
mod parse;
pub mod refresh;
mod rerun;
mod review_delivery;
mod rollup;

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_engine::CheckState;
use orbit_exec::ExecRequest;
use orbit_types::plugin::is_full_commit_id;
use orbit_types::workflow::MergeMessage;
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;

use gh::{
    forge_refusal_reason, task_forge_gh_request, task_forge_gh_request_as, view_pull_request,
};
#[cfg(test)]
use parse::pull_request_blockers_from_json;
use parse::{
    classic_required_gates, graphql_ruleset_required_gates, proves, ruleset_required_contexts,
};

pub(crate) use audited::AuditedTaskPrForge;
pub use forge_type::*;
pub use gh::GhTaskPrForge;
/// How a request to refresh a pull request's head with its base branch ended;
/// shared with the delivery pipeline's base-inherited refresh [ORB-26860].
pub use orbit_types::workflow::PullRequestRefreshOutcome;
pub use refresh::{BaseMergeInspection, inspect_base_merge};
pub use review_delivery::{ReviewDelivery, ReviewDeliveryHead};

/// The forge drives a task's own pull request through leasing, landing, merge
/// and its terminal close, so it spends the host's GitHub quota as delivery.
pub(super) const FORGE_QUOTA_CALLER: orbit_tools::github_quota::GithubCaller =
    orbit_tools::github_quota::GithubCaller::Delivery;

/// The forge assigns its merge, merge-method and CI rerun requests to the
/// mutation class, which may spend the Core delivery reserve. GraphQL requests
/// have no delivery reserve to spend, and an exhaustion hold still blocks them.
pub(super) const FORGE_MUTATION_QUOTA_CALLER: orbit_tools::github_quota::GithubCaller =
    orbit_tools::github_quota::GithubCaller::DeliveryMutation;

#[cfg(test)]
mod tests;
