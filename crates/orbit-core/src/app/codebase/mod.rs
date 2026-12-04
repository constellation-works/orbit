//! The codebase app: which repository files are expensive or risky to
//! change, one path's standing, and which files change alongside them.
//!
//! [`Command::Operation`] is a verb of the codebase noun in the operation
//! registry (`orbit_common::governance::codebase`) with its fields, named and
//! typed as the verb's spec declares; its [`Outcome::Value`] carries the JSON
//! that spec documents. Such a command from a surface still runs through the
//! generic tool entry, which checks the fields against the spec, decides the
//! tool row and reaches the codebase tool handler. The handler calls [`exec`]
//! again from inside that entry, and that call runs the flow.
//!
//! The scans and the regression layers the dashboard slices and checks its
//! selection against are read models: their [`Outcome`] is the model.
//!
//! Tier: composing. Names: task, run, review.

mod detail;

mod diff_stat;

mod fact;

mod landed;

mod lock_wait;

mod operation;

mod pilot;

mod regression;

mod related;

mod risk;

mod section;

mod service;

mod stored;

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::governance::codebase::CodebaseVerb;
use orbit_config::RegressionLayerDefinition;
use serde_json::Value;

use super::exec::{self, App, Operation};
use super::tool_call;
pub use super::tool_call::Input;
use crate::Core;

// Surface re-exports: what the CLI, dashboard and composition name from this subject.
pub use diff_stat::{DIFF_STATS_BACKFILL_DEFAULT_LIMIT, DiffStatsBackfill};
pub use fact::CodebaseFacts;
pub use orbit_store::contract::LandedDiffStats;
pub use regression::RegressionFilter;
pub use risk::{TASK_RISKINESS_ESTIMATOR_VERSION, TaskRiskinessModel};
pub use service::{
    CodebaseQuery, RelatedQuery, codebase_analytics, codebase_path_detail, codebase_related,
};

// Crate-internal re-exports for sibling apps, units and adapters.
#[cfg(not(feature = "test-support"))]
pub(crate) use diff_stat::landed_diff_stats;
pub(crate) use diff_stat::{
    ReviewPort, TaskPort, backfill_landed_diff_stats, landed_task_lines_changed,
    record_direct_landing_diff_stats,
};
pub(crate) use fact::{
    Anchor, BlockCause, SettledFailure, actor_kind, classify_block, failed_claim_settlements_of,
};
pub(crate) use service::codebase_scan_with_tasks;
#[cfg(test)]
use service::test_mark_absent_row_with_lookup;
use service::{codebase_related_scan, codebase_scan};
#[cfg(not(feature = "test-support"))]
use service::{scan_analytics, scan_path_detail, scan_related};
// `PilotAssessment` is named only by scorecard test fixtures.
#[allow(unused_imports)]
pub(crate) use pilot::{
    Assessment as PilotAssessment, Contest, HeldWait, PilotEvidence, PilotRun, PilotRuns,
    pilot_evidence,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use risk::task_riskiness_model;

// Integration-fixture re-exports behind the dev-only `test-support` feature.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use diff_stat::landed_diff_stats;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use risk::task_riskiness_model;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use service::{scan_analytics, scan_path_detail, scan_related};

/// What the codebase app can be asked to do.
pub enum Command {
    /// A registry verb of the codebase noun and the fields it is called with.
    Operation(CodebaseVerb, Input),
    /// The dashboard's read of the workspace's history-only scan.
    Scan,
    /// The dashboard's read of the related-file scan for a selection's window.
    RelatedScan(CodebaseQuery),
    /// The dashboard's read of the workspace's `workflow.regression_layers`.
    RegressionLayers,
    /// Diff statistics for deliveries landed since the cutoff.
    LandedDiffStats(Option<DateTime<Utc>>),
    /// The estimator underlying the dashboard's task riskiness scores.
    TaskRiskinessModel,
}

/// What a command produced.
pub enum Outcome {
    /// The JSON a registry verb's spec documents.
    Value(Value),
    /// A codebase scan.
    Facts(CodebaseFacts),
    /// The configured regression layers.
    RegressionLayers(Vec<RegressionLayerDefinition>),
    /// Landed delivery statistics.
    LandedDiffStats(Vec<LandedDiffStats>),
    /// The fitted task riskiness model.
    TaskRiskinessModel(TaskRiskinessModel),
}

impl Outcome {
    /// The JSON this outcome carries, for a command that answers JSON.
    pub fn into_value(self) -> Result<Value, crate::Error> {
        match self {
            Self::Value(value) => Ok(value),
            Self::Facts(_)
            | Self::RegressionLayers(_)
            | Self::LandedDiffStats(_)
            | Self::TaskRiskinessModel(_) => Err(OrbitError::Execution(
                "codebase read model has no JSON document".to_string(),
            )),
        }
    }
}

/// Why a codebase command failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A flow, or the tool entry in front of it, refused or failed the
    /// command.
    #[error(transparent)]
    Flow(#[from] OrbitError),
}

impl From<Error> for crate::Error {
    fn from(error: Error) -> Self {
        match error {
            Error::Flow(error) => error,
        }
    }
}

struct CodebaseApp;

impl App for CodebaseApp {
    type Command = Command;
    type Outcome = Outcome;
    type Error = Error;

    fn operation(command: &Command) -> Operation {
        match command {
            // The generic tool entry decides the tool row.
            Command::Operation(verb, input) => {
                Operation::of(*verb, &input.fields).without_tool_row()
            }
            Command::Scan => Operation::dashboard_read("codebase", "scan"),
            Command::RelatedScan(_) => Operation::dashboard_read("codebase", "related-scan"),
            Command::RegressionLayers => Operation::dashboard_read("codebase", "regression-layers"),
            Command::LandedDiffStats(_) => {
                Operation::dashboard_read("codebase", "landed-diff-stats")
            }
            Command::TaskRiskinessModel => {
                Operation::dashboard_read("codebase", "task-riskiness-model")
            }
        }
    }

    fn run(core: &Core, command: Command) -> Result<Outcome, Error> {
        let runtime = core.runtime();
        Ok(match command {
            Command::Operation(verb, input) => Outcome::Value(tool_call::run(
                core,
                verb,
                input,
                |runtime, input, _caller| operation::dispatch(runtime, verb, input),
            )?),
            Command::Scan => Outcome::Facts(codebase_scan(runtime)?),
            Command::RelatedScan(query) => Outcome::Facts(codebase_related_scan(runtime, &query)?),
            Command::RegressionLayers => {
                Outcome::RegressionLayers(runtime.regression_layers().to_vec())
            }
            Command::LandedDiffStats(since) => {
                Outcome::LandedDiffStats(landed_diff_stats(runtime, since)?)
            }
            Command::TaskRiskinessModel => {
                Outcome::TaskRiskinessModel(task_riskiness_model(runtime)?)
            }
        })
    }
}

/// Run one codebase command: authorize it, audit it and return its outcome.
pub fn exec(core: &Core, command: Command) -> Result<Outcome, crate::Error> {
    exec::run::<CodebaseApp>(core, command)
}

#[cfg(test)]
mod tests;
