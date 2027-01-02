//! The attention app: what is waiting on the operator, and a wait that
//! blocks until that changes.
//!
//! [`Command::Query`] is the query verb of the attention noun in the
//! operation registry (`orbit_common::governance::attention`) with its
//! fields, named and typed as the verb's spec declares; its
//! [`Outcome::Envelope`] carries the JSON that spec documents. Such a command
//! from a surface still runs through the generic tool entry, which checks the
//! fields against the spec, decides the tool row and reaches the attention
//! tool handler. The handler calls [`exec`] again from inside that entry, and
//! that call runs the flow.
//!
//! [`Command::Wait`] polls the same read under a session's wait grant.
//!
//! The read itself is local scopes, source derivation and the destination
//! side of federation. Filters, the cursor and the public page live with the
//! operation in `orbit_common::governance::attention`, so the federated
//! aggregator applies the same rules once over every host.
//!
//! Tier: composing. Names: task, run, notice, resident, routine.

mod awaited_party;
mod drain_keeper_source;
mod host;
mod next_run;
mod notice_source;
mod partial;
mod provider;
pub(super) mod query;
mod routine_source;
mod run_memory;
mod runtime_source;
mod source;
mod stale_base_source;
mod stranded_repair;
mod wait;
mod wait_grant;

use orbit_common::governance::attention::AttentionVerb;
use orbit_common::governance::attention::short::{self, AttentionView};
use orbit_common::governance::authorization::DASHBOARD_ATTENTION_NEXT_RUN;
use orbit_types::tool::AttentionKind;
use serde_json::{Map, Value};
use std::collections::BTreeMap;

use super::exec::{self, App, Operation};
use super::tool_call;
use crate::Core;
use crate::app::DashboardOrigin;
use crate::app::resident;
use crate::runtime::Base;
use query::{
    ATTENTION_AGE_BUMP_HOURS, ATTENTION_CI_CACHE_SECONDS, ATTENTION_RUN_STUCK_AFTER_MINUTES,
    ATTENTION_RUN_WINDOW_HOURS, ATTENTION_SOURCE_TIMEOUT_SECONDS,
};

pub use super::tool_call::Input;
pub use wait::{AttentionWaitOutcome, AttentionWaitStatus, wait_with_grant};

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use provider::{ci_in_flight_waiter_count_for_test, expire_ci_cache_for_test};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use query::{
    ResidentDueAttention, query_with_timeouts_for_test, query_with_workspace_timeout_for_test,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use wait::wait_with_workspace_timeout_for_test;

/// What the attention app can be asked to do.
pub enum Command {
    /// The attention read, called with its fields.
    Query(Input),
    /// Block until the read's delta is non-empty or its degraded set
    /// changes, or `timeout` passes. The wait grant is the one the process
    /// environment carries in `ORBIT_ATTENTION_WAIT_TOKEN`.
    Wait {
        /// The read's filters and cursor.
        fields: Map<String, Value>,
        /// The longest to wait.
        timeout: String,
        /// The gap between polls.
        interval: Option<String>,
    },
    /// The §3.1 card a dashboard press shows for one attention item's
    /// write `next` (or `also` entry), derived fresh for its workspace and
    /// kind.
    NextCard {
        /// The attention item id (`att_<kind>_<digest>`).
        item_id: String,
        /// The item's kind, bounding the fresh derivation.
        kind: String,
        /// Optional index into `item.next.also`; `None` selects `item.next`.
        also: Option<usize>,
    },
    /// Run one attention item's write `next` (or `also` entry) once as the
    /// operator, when the fresh read still names the call its card showed.
    RunNext {
        /// The attention item id (`att_<kind>_<digest>`).
        item_id: String,
        /// The item's kind, bounding the fresh derivation.
        kind: String,
        /// Optional index into `item.next.also`; `None` selects `item.next`.
        also: Option<usize>,
        /// The tool the card showed.
        tool: String,
        /// The input the card showed.
        input: Value,
        /// The inputs the step `needs`, typed at the press.
        values: BTreeMap<String, String>,
        /// The dashboard session that pressed it, for the audit row.
        origin: DashboardOrigin,
    },
}

/// What a command produced.
pub enum Outcome {
    /// The attention envelope the read's spec documents.
    Envelope(Value),
    /// How the wait ended, with the last envelope it read.
    Waited(AttentionWaitOutcome),
    /// An attention next-step §3.1 card, or the call a press made and the
    /// tool's answer.
    NextPress(Value),
}

struct AttentionApp;

impl App for AttentionApp {
    type Command = Command;

    type Outcome = Outcome;

    type Error = crate::Error;

    fn operation(command: &Command) -> Operation {
        // The generic tool entry decides the read's tool row; the wait calls
        // no tool. Both are audited as the read they repeat.
        match command {
            Command::Query(input) => {
                Operation::of(AttentionVerb::Query, &input.fields).without_tool_row()
            }
            Command::Wait { fields, .. } => {
                Operation::of(AttentionVerb::Query, &Value::Object(fields.clone()))
                    .without_tool_row()
            }
            Command::NextCard { .. } => Operation::dashboard_read("attention", "next-card"),
            Command::RunNext {
                item_id,
                kind,
                tool,
                origin,
                ..
            } => Operation::dashboard_read("attention", "next-run")
                .requires(&DASHBOARD_ATTENTION_NEXT_RUN)
                .dashboard_row(
                    &DASHBOARD_ATTENTION_NEXT_RUN,
                    item_id.clone(),
                    serde_json::json!({ "kind": kind, "tool": tool }),
                    origin.clone(),
                )
                .sent_name(
                    Some("kind"),
                    kind,
                    AttentionKind::NAMES.contains(&kind.as_str()),
                )
                .sent_name(Some("tool"), tool, false),
        }
    }

    fn run(core: &Core, command: Command) -> Result<Outcome, crate::Error> {
        Ok(match command {
            Command::Query(input) => Outcome::Envelope(tool_call::run_unparsed(
                core,
                AttentionVerb::Query,
                input,
                |runtime, input, caller| {
                    let resident_scope = resident::resident_cycle_attention_scope(
                        runtime.stored(),
                        caller.run_id.as_deref(),
                    );
                    let mint = input.get("wait_grant").and_then(Value::as_bool) == Some(true);
                    let view = short::parse_attention_view(input.get("view"))?;
                    let candidate_read =
                        input.get("candidate_read").and_then(Value::as_bool) == Some(true);
                    query::attention_query(runtime, input, &caller.session, resident_scope.as_ref())
                        .and_then(|response| {
                            let response = if mint {
                                wait_grant::with_wait_grant(runtime.base(), response)?
                            } else {
                                response
                            };
                            if view == AttentionView::Short && !candidate_read {
                                short::project_attention_short_value(response)
                            } else {
                                Ok(response)
                            }
                        })
                },
            )?),
            Command::Wait {
                fields,
                timeout,
                interval,
            } => {
                let token = core
                    .base()
                    .env()
                    .orbit_attention_wait_token()
                    .and_then(std::ffi::OsStr::to_str)
                    .unwrap_or_default();
                Outcome::Waited(wait_with_grant(
                    core,
                    token,
                    Value::Object(fields),
                    &timeout,
                    interval.as_deref(),
                )?)
            }
            Command::NextCard {
                item_id,
                kind,
                also,
            } => Outcome::NextPress(next_run::next_card(core, &item_id, &kind, also)?),
            Command::RunNext {
                item_id,
                kind,
                also,
                tool,
                input,
                values,
                origin: _,
            } => Outcome::NextPress(next_run::run_next(
                core,
                next_run::AttentionNextPress {
                    item_id: &item_id,
                    kind: &kind,
                    also,
                    tool: &tool,
                    input: &input,
                    values,
                },
            )?),
        })
    }
}

/// Annotate every item's `next` and `also` entries in an attention envelope
/// with `writes: true | false` according to `core`'s tool registry.
pub fn annotate_next_writes(core: &Core, envelope: &mut Value) -> Result<(), crate::Error> {
    next_run::annotate_envelope_writes(core.host()?, envelope);
    Ok(())
}

/// Run one attention command: authorize it, audit it and return its outcome.
pub fn exec(core: &Core, command: Command) -> Result<Outcome, crate::Error> {
    exec::run::<AttentionApp>(core, command)
}

/// Whether this caller reaches host-credentialed reads through a plugin
/// broker: a sandboxed agent, which holds no forge credentials of its own.
/// Tool dispatch forwards such a caller's `github.*` reads by the same test.
fn behind_broker(runtime: &Base) -> bool {
    cfg!(unix) && runtime.env().orbit_plugin_broker().is_some()
}

#[cfg(test)]
mod tests;
