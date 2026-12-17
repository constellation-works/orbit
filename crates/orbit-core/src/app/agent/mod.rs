//! The agent app: the agent scorecards, the model ranking, the vision probe,
//! the agent corpus and the recorded CI failures.
//!
//! [`Command::Operation`] is a verb of the agents noun in the operation
//! registry (`orbit_common::governance::agents`) with its fields, named and
//! typed as the verb's spec declares; its [`Outcome::Value`] carries the JSON
//! that spec documents. Such a command from a surface still runs through the
//! generic tool entry, which checks the fields against the spec, decides the
//! tool row and reaches the agents tool handler. The handler calls [`exec`]
//! again from inside that entry, and that call runs the flow.
//!
//! The ranking, its calibration and the vision probe are hand-written
//! commands outside the registry. The scan and the facts the dashboard slices
//! from it are read models: their [`Outcome`] is the model.
//!
//! Tier: composing. Names: task, run, codebase.

mod api;
mod attribution;
mod candidate;
mod ci_failure;
mod crew_name;
mod effort;
mod effort_backfill;
mod fact;
mod hand;
mod operation;
mod query;
mod rank;
mod record;
mod role;
mod score;
mod task_port;
mod vision_probe;

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::governance::agents::AgentsVerb;
use orbit_config::TaskTypeDefinition;
use orbit_types::record::CrewDiscoveryV1;
use serde_json::Value;

use super::exec::{self, App, Operation};
use super::tool_call;
use crate::Core;
#[cfg(not(feature = "test-support"))]
use attribution::Owner;
#[cfg(not(feature = "test-support"))]
use fact::Problem;
use query::WindowBounds;

// Surface re-exports: what the CLI, dashboard and composition name from this subject.
pub use super::tool_call::Input;
pub use api::{
    agent_attribution, agent_by_type_scorecard, agent_detail_with_effort, agent_scorecard,
    agent_size_curves,
};
pub use ci_failure::CiFailureQuery;
pub use effort_backfill::{ClaimedEffortBackfill, DispatchEffortBackfill};
pub use fact::AgentFacts;
pub use rank::{RankQuery, RankSeasons, agent_rank};
pub use vision_probe::{VisionProbeReport, VisionProbeResult, VisionProbeRow, VisualHold};
pub use vision_probe::{vision_probe, visual_hold};
// Crate-internal re-exports for sibling apps, units and adapters.
pub(crate) use effort::leaf_reported_effort;
#[cfg(not(feature = "test-support"))]
pub(crate) use effort_backfill::backfill_claimed_leaf_effort;
pub(crate) use effort_backfill::backfill_dispatch_effort;
#[cfg(not(feature = "test-support"))]
pub(crate) use fact::ExecutionMode;
pub(crate) use fact::{review_gate_verdicts, task_execution_modes};
pub(crate) use task_port::TaskPort;

// Integration-fixture re-exports behind the dev-only `test-support` feature.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use api::{agent_detail, agent_role_scorecard, agent_scan, per_task_export};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use attribution::Owner;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use effort_backfill::{ClaimedEffortOutcome, backfill_claimed_leaf_effort};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use fact::{ExecutionMode, Problem};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use hand::task_handled_by;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use rank::rank;

/// The model of a row whose runs recorded none.
const MODEL_UNKNOWN: &str = "model unknown";

/// The crew of a row whose attempt no job run records.
const CREW_UNKNOWN: &str = "crew unknown";

const DEFAULT_WINDOW: &str = "30d";

const DEFAULT_MIN_SUPPORT: usize = 10;

/// The selectable count windows: name and how many of the newest delivery
/// attempts in the scan the window reaches back over. They describe the
/// work, not the calendar, so a break between deliveries never empties them
/// while the scan still holds the work.
const COUNT_WINDOWS: &[(&str, usize)] = &[
    ("last50", 50),
    ("last200", 200),
    ("last500", 500),
    ("last1000", 1000),
];

/// The selectable windows: requested name, the window served and its hours.
/// `all` is served as 90 days, the scan's reach.
const WINDOWS: &[(&str, &str, i64)] = &[
    ("1h", "1h", 1),
    ("24h", "24h", 24),
    ("7d", "7d", 7 * 24),
    ("30d", "30d", 30 * 24),
    ("90d", "90d", fact::SCAN_DAYS * 24),
    ("all", "90d", fact::SCAN_DAYS * 24),
];

/// An agent role, each with its own scorecard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AgentRole {
    /// The implementation runs that did a task's work, credited to their
    /// crew and model.
    Implementers,
    /// The review gate attempts and the review jobs that file findings,
    /// credited to their crew and model.
    Reviewers,
    /// The task-pilot run behind each task's newest assessment, credited to
    /// its crew and model.
    Pilots,
}

impl AgentRole {
    /// Every role, in the fixed role order: implementers, reviewers, then
    /// pilots. The derived `Ord` follows declaration order, which matches
    /// this order, so keep the two in step when a role is added.
    pub const ALL: [AgentRole; 3] = [
        AgentRole::Implementers,
        AgentRole::Reviewers,
        AgentRole::Pilots,
    ];

    /// Parses a canonical wire name, ignoring surrounding whitespace. Any
    /// other input, including another case, is an `InvalidInput` error.
    pub fn parse(name: &str) -> Result<Self, OrbitError> {
        Self::ALL
            .into_iter()
            .find(|role| role.as_str() == name.trim())
            .ok_or_else(|| {
                OrbitError::InvalidInput(format!(
                    "role must be one of implementers, reviewers or pilots; got '{name}'"
                ))
            })
    }

    /// The canonical wire name: the lowercase plural that responses report
    /// for the role and that `parse` accepts. Each role has exactly one name.
    pub fn as_str(self) -> &'static str {
        match self {
            AgentRole::Implementers => "implementers",
            AgentRole::Reviewers => "reviewers",
            AgentRole::Pilots => "pilots",
        }
    }
}

/// Which tasks implementer metrics count, by their derived
/// `ExecutionMode`. Unclassified tasks are in none. Cost and run time
/// count managed tasks whatever the scope: interactive work records none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExecutionScope {
    /// Managed tasks only, the default.
    #[default]
    Managed,
    /// Managed and interactive tasks together.
    All,
    /// Interactive tasks only, as a separate series.
    Interactive,
}

impl ExecutionScope {
    const ALL: [ExecutionScope; 3] = [
        ExecutionScope::Managed,
        ExecutionScope::All,
        ExecutionScope::Interactive,
    ];

    /// The scope's wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            ExecutionScope::Managed => "managed",
            ExecutionScope::All => "all",
            ExecutionScope::Interactive => "interactive",
        }
    }

    /// Whether a task executed as `mode` is counted.
    pub(crate) fn admits(self, mode: ExecutionMode) -> bool {
        match self {
            ExecutionScope::Managed => mode == ExecutionMode::Managed,
            ExecutionScope::All => mode != ExecutionMode::Unclassified,
            ExecutionScope::Interactive => mode == ExecutionMode::Interactive,
        }
    }
}

/// Which reviewer work the reviewers scorecard counts. Gate settlements and
/// sweep review jobs are different populations: a gate review is a unit even
/// when it is clean and can be charged misses, false rejects and failed
/// fixes, while a sweep job is a unit only when it filed findings and none of
/// those charges reach it. Mixing them ranks one against the other, so each
/// scope has its own units, scores, ranks and fleet average.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReviewScope {
    /// Gate settlements and review jobs together, the default.
    #[default]
    All,
    /// PR review gate settlements only.
    Gate,
    /// Review jobs that filed findings only.
    Sweep,
}

impl ReviewScope {
    const ALL: [ReviewScope; 3] = [ReviewScope::All, ReviewScope::Gate, ReviewScope::Sweep];

    /// The scope's wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            ReviewScope::All => "all",
            ReviewScope::Gate => "gate",
            ReviewScope::Sweep => "sweep",
        }
    }

    /// Whether review gate settlements are counted.
    pub(crate) fn gate(self) -> bool {
        self != ReviewScope::Sweep
    }

    /// Whether review job attempts are counted.
    pub(crate) fn sweep(self) -> bool {
        self != ReviewScope::Gate
    }
}

/// A validated selection: the window, its optional exclusive end, the units
/// a row needs before it is ranked, which executions implementer metrics
/// count and which reviewer work the reviewers scorecard counts.
#[derive(Debug, Clone, Copy)]
pub struct AgentQuery {
    requested: &'static str,
    window: &'static str,
    span: WindowSpan,
    min_support: usize,
    execution: ExecutionScope,
    reviews: ReviewScope,
    /// Exclusive end. `None` leaves the upper bound open, so an omitted
    /// `until` counts the same work as a window that ends now.
    until: Option<DateTime<Utc>>,
}

/// How far back a window reaches.
#[derive(Debug, Clone, Copy)]
enum WindowSpan {
    /// This many hours ending at `until`, or now when `until` is omitted.
    Hours(i64),
    /// Back to the start of the newest this many delivery attempts.
    Attempts(usize),
}

/// What the agent app can be asked to do.
pub enum Command {
    /// A registry verb of the agents noun and the fields it is called with.
    Operation(AgentsVerb, Input),
    /// Rank implementer models for a selection.
    Rank(RankQuery),
    /// Calibrate the ranking's noise scales and record a new season.
    RankCalibrate(RankQuery),
    /// Run the image canary once per named crew, or once per enabled
    /// configured crew when none is named.
    VisionProbe {
        /// The crews to probe; empty probes every enabled crew.
        crews: Vec<String>,
        /// Seconds to wait for the launched probe runs to settle, as one
        /// shared deadline; a run still unsettled then reports `timeout`.
        timeout_seconds: u64,
    },
    /// The dashboard's read of the workspace's agent scan.
    Scan,
    /// The dashboard's read of the workspace's configured task types.
    TaskTypes,
    /// The dashboard's read of the workspace's ranking seasons.
    RankSeasons,
    /// The dashboard's read of the recorded required-check failures.
    CiFailures(CiFailureQuery),
    /// Discover effective crews for a workspace, for MCP workspace discovery.
    CrewDiscovery {
        /// Registered logical workspace id.
        workspace_id: String,
        /// Registered owner machine id, if any.
        owner_machine_id: Option<String>,
    },
}

/// What a command produced.
pub enum Outcome {
    /// The JSON a registry verb, the ranking, its calibration or the CI
    /// failure read documents.
    Value(Value),
    /// The vision probe's report.
    VisionProbe(VisionProbeReport),
    /// The agent scan.
    Scan(Box<AgentFacts>),
    /// The configured task types.
    TaskTypes(Vec<TaskTypeDefinition>),
    /// The ranking seasons on file.
    RankSeasons(RankSeasons),
    /// Effective crew discovery for one workspace.
    CrewDiscovery(CrewDiscoveryV1),
}

impl Outcome {
    /// The JSON this outcome carries, for a command that answers JSON.
    pub fn into_value(self) -> Result<Value, crate::Error> {
        match self {
            Self::Value(value) => Ok(value),
            Self::VisionProbe(report) => serde_json::to_value(&report)
                .map_err(|error| OrbitError::Execution(error.to_string())),
            Self::CrewDiscovery(discovery) => serde_json::to_value(discovery).map_err(|error| {
                OrbitError::Execution(format!("serialize crew discovery: {error}"))
            }),
            Self::Scan(_) | Self::TaskTypes(_) | Self::RankSeasons(_) => Err(
                OrbitError::Execution("agent read model has no JSON document".to_string()),
            ),
        }
    }
}

struct AgentApp;

impl App for AgentApp {
    type Command = Command;

    type Outcome = Outcome;

    type Error = crate::Error;

    fn operation(command: &Command) -> Operation {
        match command {
            // The generic tool entry decides the tool row.
            Command::Operation(verb, input) => {
                Operation::of(*verb, &input.fields).without_tool_row()
            }
            // The ranking reads the scan and writes no invocation row.
            Command::Rank(_) => Operation::command("agents", "rank")
                .without_command_row()
                .without_invocation_audit(),
            // Calibration writes the workspace's season file.
            Command::RankCalibrate(_) => Operation::command("agents", "rank-calibrate")
                .target(Some("rank_season"), None)
                .without_command_row(),
            // The probe submits one canary run per crew.
            Command::VisionProbe { .. } => Operation::command("agents", "vision-probe")
                .target(Some("crew"), None)
                .without_command_row(),
            Command::Scan => Operation::dashboard_read("agents", "scan"),
            Command::TaskTypes => Operation::dashboard_read("agents", "task-types"),
            Command::RankSeasons => Operation::dashboard_read("agents", "rank-seasons"),
            Command::CiFailures(_) => Operation::dashboard_read("agents", "ci-failures"),
            Command::CrewDiscovery { .. } => Operation::dashboard_read("agents", "crew-discovery"),
        }
    }

    fn run(core: &Core, command: Command) -> Result<Outcome, crate::Error> {
        Ok(match command {
            Command::Operation(verb, input) => Outcome::Value(tool_call::run(
                core,
                verb,
                input,
                |runtime, input, caller| operation::dispatch(runtime, verb, input, caller),
            )?),
            Command::Rank(query) => Outcome::Value(rank::rank(core.run()?, &query)?),
            Command::RankCalibrate(query) => {
                Outcome::Value(rank::agent_rank_calibrate(core.run()?, &query)?)
            }
            Command::VisionProbe {
                crews,
                timeout_seconds,
            } => Outcome::VisionProbe(crate::app::agent::vision_probe(
                core.run()?,
                &crews,
                timeout_seconds,
            )?),
            Command::Scan => Outcome::Scan(Box::new(api::agent_scan(core.run()?)?)),
            Command::TaskTypes => Outcome::TaskTypes(core.base().task_types().to_vec()),
            Command::RankSeasons => Outcome::RankSeasons(rank::agent_rank_seasons(core.base())?),
            Command::CiFailures(query) => {
                Outcome::Value(ci_failure::ci_failure_records(core.stored()?, &query)?)
            }
            Command::CrewDiscovery {
                workspace_id,
                owner_machine_id,
            } => Outcome::CrewDiscovery(
                core.base()
                    .crew_discovery(&workspace_id, owner_machine_id)?,
            ),
        })
    }
}

/// Run one agent command: authorize it, audit it and return its outcome.
pub fn exec(core: &Core, command: Command) -> Result<Outcome, crate::Error> {
    exec::run::<AgentApp>(core, command)
}

#[cfg(test)]
mod tests;
