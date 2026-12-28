//! The search app: query tasks, friction and decisions, and rebuild the task
//! search index.
//!
//! [`Command::Operation`] holds the query verb of the search noun in the operation
//! registry (`orbit_common::governance::search`) with its fields, named and
//! typed as the verb's spec declares; its [`Outcome::Value`] carries the JSON
//! that spec documents. Such a command from a surface still runs through the
//! generic tool entry, which checks the fields against the spec, decides the
//! tool row and reaches the search tool handler. The handler calls [`exec`]
//! again from inside that entry, and that call runs the flow.
//!
//! Reindexing is local maintenance outside the registry.
//!
//! Tier: composing. Names: task.

mod candidate;
mod convert;
mod decision;
mod federated;
mod filter;
mod friction;
mod merge;
mod model;
mod operation;
mod request;
mod runtime;

use orbit_common::OrbitError;
use orbit_common::governance::operation::OperationVerb;
use orbit_common::governance::search::SearchVerb;
use orbit_search::SearchIndexStats;
use serde_json::Value;

use super::exec::{self, App, Operation};
use super::tool_call;
use crate::Core;
use crate::unit::friction::can_widen;
use crate::unit::friction::tool_hub_granted;
use merge::merge_round_robin;

pub use super::tool_call::Input;
pub(crate) use model::{GlobalSearchHit, whitespace_query_note};
pub use model::{
    GlobalSearchKind, GlobalSearchParams, GlobalSearchResponse, default_status_filter_note_for_cli,
};
pub(crate) use request::search_with_profile;
// Surface re-exports: what the CLI, dashboard and composition name from this subject.
pub use request::{SearchRequest, SearchRequestProfile};
pub(crate) use runtime::search_index_coverage;

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use runtime::{global_search, search_reindex};

const DEFAULT_LIMIT: usize = 10;

/// Upper bound on results per query. The limit comes straight from CLI and
/// MCP callers and sizes result buffers, so an unbounded value could request
/// an allocation large enough to abort the process.
const MAX_LIMIT: usize = 1_000;

/// What the search app can be asked to do.
pub enum Command {
    /// A registry verb of the search noun and the fields it is called with.
    Operation(SearchVerb, Input),
    /// Rebuild the task search index from the task store. The fields are the
    /// query flags the invocation carried, which name its audit row.
    Reindex(Input),
    /// Search using the dashboard's HTTP request profile.
    DashboardSearch(SearchRequest),
}

/// What a command produced.
pub enum Outcome {
    /// The JSON a registry verb's spec documents.
    Value(Value),
    /// What the rebuilt index holds.
    Reindexed(SearchIndexStats),
    /// The dashboard's search response.
    DashboardSearch(GlobalSearchResponse),
}

impl Outcome {
    /// The JSON this outcome carries.
    pub fn into_value(self) -> Result<Value, crate::Error> {
        match self {
            Self::Value(value) => Ok(value),
            Self::Reindexed(stats) => serde_json::to_value(stats)
                .map_err(|error| OrbitError::Execution(error.to_string())),
            Self::DashboardSearch(response) => serde_json::to_value(response)
                .map_err(|error| OrbitError::Execution(error.to_string())),
        }
    }
}

struct SearchApp;

impl App for SearchApp {
    type Command = Command;

    type Outcome = Outcome;

    type Error = crate::Error;

    fn operation(command: &Command) -> Operation {
        match command {
            // The generic tool entry decides the tool row.
            Command::Operation(verb, input) => Operation::of(*verb, &input.fields)
                .without_tool_row()
                .subcommand(audit_subcommand(&verb.spec().cli_path.join("-"), input)),
            Command::Reindex(input) => Operation::of(SearchVerb::Query, &input.fields)
                .without_tool_row()
                .subcommand(audit_subcommand("reindex", input)),
            Command::DashboardSearch(_) => Operation::dashboard_read("search", "search"),
        }
    }

    fn run(core: &Core, command: Command) -> Result<Outcome, crate::Error> {
        Ok(match command {
            Command::Operation(verb, input) => Outcome::Value(tool_call::run(
                core,
                verb,
                input,
                |runtime, input, caller| {
                    operation::dispatch(
                        runtime,
                        verb,
                        input,
                        tool_hub_granted(runtime, &caller.session),
                    )
                },
            )?),
            Command::Reindex(_) => Outcome::Reindexed(runtime::search_reindex(core.stored()?)?),
            Command::DashboardSearch(request) => Outcome::DashboardSearch(search_with_profile(
                core.run()?,
                SearchRequestProfile::Http,
                request,
                core.caller().is_dashboard_operator() && can_widen(core.stored()?),
            )?),
        })
    }
}

/// Run one search command: authorize it, audit it and return its outcome.
pub fn exec(core: &Core, command: Command) -> Result<Outcome, crate::Error> {
    exec::run::<SearchApp>(core, command)
}

/// The audit label search has always been recorded under: the mode, then the
/// searched kind.
fn audit_subcommand(mode: &str, input: &Input) -> String {
    let kind = input
        .fields
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("all");
    format!("{mode}:{kind}")
}
