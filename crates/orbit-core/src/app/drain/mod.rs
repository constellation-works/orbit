//! The drain app: the commands and reads that compose the drain units above
//! the run app (`unit::distributed`, `unit::pull_drain`,
//! `unit::workspace_auto` and `unit::backlog_forecast`). Each builds a run
//! command, so a surface runs it through `app::run::exec`, which authorizes
//! and audits it under the run subject as before.
//!
//! Tier: composing. Names: run.

mod dashboard;
mod inspection;
mod submission;
mod tool;

pub use dashboard::{
    backlog_forecast, dashboard_readiness, drain_phase, executor_readiness_keys, fleet_readiness,
    fleet_readiness_facts, forecast_accuracy,
};
pub use inspection::{accuracy, hydrate, readiness, settlements};
pub use submission::pull;
pub(crate) use tool::{prepare_input, tool};
// Surface re-exports: what the CLI, dashboard and composition name from this subject.
pub use crate::unit::backlog_forecast::BacklogForecastHistory;
pub use crate::unit::distributed::{
    FollowerRunObserver, LeafHydrationOutcome, LeafHydrationRequest, PULL_START_CONFLICT_ARG_IDS,
    PULL_START_HOST_REQUIRES_ARG_ID, PullStartOptionsSupplied, WorkspacePullRequest,
    pull_start_review_refusal,
};
pub use crate::unit::workspace_auto::{
    QueuedDrain, ReadinessApprovalReport, ReadinessApprovals, ReadinessAutoFix, ReadinessCapacity,
    ReadinessForecast, ReadinessForecastHeadroom, ReadinessReport, ReadinessRuntime, ReadinessTask,
};
