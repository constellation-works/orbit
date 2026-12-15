//! The friction app: report, list and triage friction records.
//!
//! [`Command`] is the typed form of the friction noun's verb enum in the
//! operation registry (`orbit_common::governance::friction`), which stays the
//! contract every surface shares: a command's fields are named and typed as
//! its verb's spec declares, and its [`Outcome`] carries the record JSON that
//! spec documents.
//!
//! A command from a surface still runs through the generic tool entry, which
//! checks the fields against the spec, routes a worker's call to its owner
//! and reaches the friction tool handler. The handler calls [`exec`] again
//! from inside that entry, and that call runs the flow. So every friction
//! entry ends in the flows below, and the surface's call is the one the
//! chokepoint audits.
//!
//! Tier: composing. Names: task, search.

mod add;
mod dispatch;
mod list;
mod record;
mod reference;
mod rehome;
mod resolve;
mod show;
mod stats;
mod tags;
mod update;

use orbit_common::OrbitError;
use orbit_common::governance::friction::FrictionVerb;
use orbit_common::governance::operation::OperationVerb;
use orbit_common::security::redaction::redact_sensitive_env_json;
use orbit_tools::ToolContext;
use serde_json::{Map, Value, json};

use super::exec::{self, App, Operation};
use crate::Core;
use crate::app::exec::Caller;
use crate::app::tool_call::ToolInvocationPort;
use crate::unit::friction as scope;
use dispatch::FrictionApp;

// What the worker's owner-routed friction write shares with `add`.
pub(crate) use self::add::{add_params, resolve_applicability, submitted_record_json};

/// What the friction app can be asked to do: one variant per registry verb.
pub enum Command {
    /// Append a friction report.
    Add(Input),
    /// List friction records.
    List(Input),
    /// Show one friction record.
    Show(Input),
    /// Compute friction rates.
    Stats(Input),
    /// List configured taxonomy tags.
    Tags(Input),
    /// Update triage metadata.
    Update(Input),
    /// Mark a record resolved.
    Resolve(Input),
    /// Move a record into the workspace that owns it.
    Rehome(Input),
    /// Read one dashboard friction list page plus the workspace tag taxonomy in
    /// one store open, without traversing the generic tool entry twice.
    DashboardList(Input),
    /// Compute workspace friction rates for the dashboard without traversing
    /// the generic tool entry.
    DashboardStats,
    /// Compute dashboard rates for an explicit scope, origin, applicability or month.
    DashboardFilteredStats(Input),
    /// Read the workspace's configured friction tag taxonomy for MCP schema decoration.
    TagTaxonomy,
}

/// One command's fields, named as its verb's registry spec declares them,
/// and who the command is attributed to.
pub struct Input {
    fields: Value,
    reporter: Reporter,
    session: orbit_types::tool::ToolSessionContext,
}

/// Who a command is attributed to.
enum Reporter {
    /// Whoever the calling session resolves to.
    Session,
    /// A label the entry has already established, never read from the fields.
    Trusted(String),
}

/// What a command produced: the record JSON its verb's spec documents.
pub enum Outcome {
    /// The record `add` stored.
    Added(Value),
    /// The records `list` matched.
    Listed(Value),
    /// The record `show` found.
    Shown(Value),
    /// The rates `stats` computed.
    Stats(Value),
    /// The tags `tags` listed.
    Tags(Value),
    /// The record `update` changed.
    Updated(Value),
    /// The record `resolve` closed.
    Resolved(Value),
    /// The record `rehome` moved.
    Rehomed(Value),
    /// One dashboard list page together with the workspace's taxonomy tags.
    DashboardListed {
        /// The `orbit.friction.list` payload (`{records, notes}` or record array).
        items: Value,
        /// The `orbit.friction.tags` JSON array.
        tags: Value,
    },
    /// The workspace's friction tag taxonomy.
    TagTaxonomy(Vec<(String, String)>),
}

/// Run one friction command: authorize it, audit it and return its outcome.
pub fn exec(core: &Core, command: Command) -> Result<Outcome, crate::Error> {
    exec::run::<FrictionApp>(core, command)
}

/// Revision used by the dashboard's workspace-local aggregate memo.
pub fn stats_revision(core: &Core) -> Result<i64, crate::Error> {
    core.stored()?.sqlite_store()?.read()?.friction().revision()
}
