//! The resident app: grant, relay to, control and read resident mandates.
//!
//! [`Command::Operation`] is a verb of the resident noun in the operation
//! registry (`orbit_common::governance::resident`) with its fields, named
//! and typed as the verb's spec declares; its [`Outcome`] carries the JSON
//! that spec documents.
//!
//! A registry command from a surface still runs through the generic tool
//! entry, which checks the fields against the spec, decides the tool row and
//! reaches the resident tool handler. The handler calls [`exec`] again from
//! inside that entry, and that call runs the flow.
//!
//! Task decision answers and resident comment admission enter through
//! the task-owned `TaskResidentPort`, bound in `app::port`. A cycle fires
//! through the `resident_due` trigger, runs as `resident_cycle_pipeline`
//! and reaches tools through the cycle guard.
//!
//! The dashboard's commands have no registry verb. Its two reads answer the
//! Residents view's models; each of its writes is decided against the
//! dashboard's resident operation and leaves one `dashboard.operations` row.
//!
//! Tier: composing. Names: task, run, automation, notice.

mod archive;
mod assignment;
mod attention_port;
mod automation_port;
mod blind;
mod classify;
mod comment;
mod config_call;
mod consensus_hold;
mod control;
mod create;
mod cycle;
mod cycle_tool;
mod dashboard;
mod decision;
mod default_right;
mod digest;
mod dispute;
mod due;
mod grant;
mod guard;
mod leader;
mod mandate;
mod metric;
mod notice_brief;
mod notice_port;
mod operation;
mod read;
mod reader;
mod routine_status_port;
mod seat;
mod shift_handoff;
mod shortfall;
mod standing_warn;
mod state_file;
mod step;
mod task_port;
mod view;
mod wake;
mod worktree;
mod would_wake;

use orbit_common::governance::resident::ResidentVerb;
use serde_json::{Map, Value};
use std::path::PathBuf;

use super::exec::{self, App, DashboardOrigin, DashboardRow, Operation};
use super::tool_call;
use crate::Core;
use mandate::{resident_cycle_routine_disabled_reason, resident_mandate_ended};
use view::ResidentView;

pub use super::tool_call::Input;
pub(crate) use attention_port::ResidentAttentionPort;
pub(crate) use automation_port::AutomationPort;
pub(crate) use comment::{
    clear_resident_checkpoint_refusal_on_accept, ensure_resident_comment_redaction_safe,
    is_checkpoint_comment_json, record_resident_checkpoint_refusal_if_live,
};
pub(crate) use config_call::{RESIDENT_CONFIG_SET_TOOL, ResidentConfigCalls};
pub(crate) use consensus_hold::take_consensus_input;
#[cfg(not(feature = "test-support"))]
pub(crate) use control::expire_resident_mandates_past_deadline;
pub(crate) use control::{
    ResidentControlState, hand_off_stopped_resident_at, resident_control_state,
};
pub(crate) use cycle_tool::resident_cycle_granted_tools;
pub(crate) use default_right::{
    DefaultRightsCommit, DefaultRightsPlanInput, DefaultRightsWritePlan,
    RESIDENT_DEFAULT_RIGHTS_KEY, plan_default_rights_change, raise_default_rights_grant_request,
    save_default_rights_record, sync_default_rights_holder_after_commit,
};
pub(crate) use due::{ResidentDue, resident_due};
#[cfg(not(feature = "test-support"))]
pub(crate) use grant::ResidentGrantCaller;
#[cfg(unix)]
pub(crate) use guard::live_cycle_home_grant;
pub(crate) use guard::{
    ResidentActionTicket, ResidentCallAdmission, ResidentCallClass, admit_resident_cycle_call,
    clear_failed_resident_action_key, close_resident_action, is_live_resident_cycle_run,
    resident_cycle_attention_scope, resident_cycle_drain_status_allowed,
    resident_workspace_is_local, resident_write_workspace,
};
pub(crate) use leader::ConsensusLeader;
pub(crate) use mandate::{RESIDENT_CYCLE_ROUTINE_TARGET, ResidentMandateState};
pub(crate) use notice_port::NoticePort;
pub(crate) use read::{resident_cycle_routine_disabled, resident_stall_of, resident_view};
pub(crate) use reader::ConsensusReader;
pub(crate) use routine_status_port::ResidentRoutineStatusPort;
pub(crate) use seat::{RESIDENT_SEATS_KEY, ResidentKeeperDecision, ResidentSeats};
pub(crate) use shortfall::ShortfallHolds;
pub(crate) use step::{ResidentCycleEvent, record_resident_cycle_event_for_run, resident_cycle_id};
#[cfg(not(feature = "test-support"))]
pub(crate) use step::{begin_resident_cycle, finish_resident_cycle};
pub(crate) use task_port::TaskPort;
pub(crate) use view::resident_mandate_from_artifact;
// Surface re-exports: what the CLI, dashboard and composition name from this subject.
pub(crate) use blind::{BlindSeats, ResidentRead};
pub use grant::{
    ResidentDashboardGrant, ResidentDashboardGrantOutcome, ResidentDashboardGrantParams,
};
pub use guard::take_failed_resident_action_key;
pub use mandate::ResidentEffectiveAuthority;
pub use orbit_runtime::authorization::route_resident_workspace_write_to_broker;

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use assignment::with_resident_activation_signal_for_test;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use comment::append_resident_checkpoint;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use control::{
    ResidentChannelCaller, ResidentControlAction, ResidentControlParams, control_resident,
    expire_resident_mandates_past_deadline,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use create::create_resident_mandate_for_test;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use cycle::{set_resident_live_cycle, with_resident_cycle_admission_checkpoint};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use default_right::grant_resident_authority_from_default_rights;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use grant::{ResidentGrantCaller, grant_resident_authority_as_dashboard_operator};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use guard::with_resident_action_close_failure;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use leader::{
    name_consensus_leader_for_test, with_election_open_arrival_signal,
    with_operator_naming_preflight_checkpoint, with_operator_naming_withdrawal_checkpoint,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use metric::resident_metrics;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use read::{list_resident_mandate_cards, show_resident_mandate};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use reader::consensus_reader_stats_for_test;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use seat::{
    ResidentKeeperDecision as ResidentShiftKeeperDecision, resident_seat_status_in_tz_for_test,
    run_resident_shift_keeper_tick_in_tz_for_test, unfilled_seat_stall_for_test,
    validate_resident_seats_owned_for_test, with_next_keeper_opening_audit_interrupt,
    with_next_keeper_rights_grant_failure, with_next_seat_mandate_control_failure,
    with_seat_admission_arrival_hook_for_test, with_seat_admission_arrival_signal_for_test,
    with_seat_admission_for_test, with_seat_admission_probe_for_test,
    with_seat_control_gap_hook_for_test,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use step::{begin_resident_cycle, finish_resident_cycle};

/// What the resident app can be asked to do.
pub enum Command {
    /// One registry verb and the fields it is called with.
    Operation(ResidentVerb, Input),
    /// Read every mandate as a card, with what the Residents view shows
    /// beside them.
    Cards {
        /// Include ended mandates.
        include_ended: bool,
    },
    /// Read one mandate as a card, for a session that is an operator's or
    /// not.
    Card {
        /// The mandate's assignment.
        task_id: String,
        /// Whether the session holds operator capability.
        operator: bool,
    },
    /// One write from an authenticated dashboard session.
    Dashboard(DashboardOrigin, Box<DashboardWrite>),
}

/// One resident write the dashboard sends.
pub enum DashboardWrite {
    /// Create a mandate's assignment and artifact.
    Create {
        /// Assignment title.
        title: String,
        /// Assignment narrative.
        description: String,
        /// Assignment complexity as the form names it; `medium` when absent.
        complexity: Option<String>,
        /// The `resident.mandate/v1` draft.
        mandate: Value,
    },
    /// Narrow, widen as an answered request, or both.
    Grant(ResidentDashboardGrantParams),
    /// The manager channel's control, as the resident control tool takes it.
    Control(Map<String, Value>),
    /// The operator's own words, as the resident relay tool takes them.
    Relay(Map<String, Value>),
}

/// The Residents view's list model.
pub struct Cards {
    /// The workspace's display label.
    pub workspace: String,
    /// One card per mandate.
    pub mandates: Vec<Value>,
    /// The configured crew registry.
    pub crews: Value,
    /// Where the workspace's resident cycle routine is defined, when the
    /// workspace has an identity.
    pub cycle_routine: Option<CycleRoutineScope>,
    /// This workspace's configured seat, when one is configured. The same
    /// `SeatStatus` object `orbit resident list` reports.
    pub seats: Vec<Value>,
}

/// The workspace whose routine definitions hold its resident cycle routine.
pub struct CycleRoutineScope {
    /// The logical catalog id the dashboard addressed.
    pub workspace_id: String,
    /// The `.orbit` directory the routine is loaded from.
    pub orbit_dir: PathBuf,
}

/// What an admitted dashboard write answered.
pub enum DashboardWritten {
    /// The JSON a create, control or relay answered with.
    Value(Value),
    /// What a grant form did.
    Granted(Box<ResidentDashboardGrant>),
}

/// What a command produced.
pub enum Outcome {
    /// The JSON a registry verb's spec documents, or one card.
    Value(Value),
    /// The list model.
    Cards(Box<Cards>),
    /// A dashboard write: what it answered, or why the session was refused.
    Dashboard(DashboardWritten),
}

impl Outcome {
    /// The JSON a registry verb or card read answered with; null otherwise.
    pub fn into_value(self) -> Value {
        match self {
            Self::Value(value) => value,
            Self::Cards(_) | Self::Dashboard(_) => Value::Null,
        }
    }
}

struct ResidentApp;

impl App for ResidentApp {
    type Command = Command;

    type Outcome = Outcome;

    type Error = crate::Error;

    fn operation(command: &Command) -> Operation {
        match command {
            // The generic tool entry decides the tool row.
            Command::Operation(verb, input) => {
                Operation::of(*verb, &input.fields).without_tool_row()
            }
            Command::Cards { .. } => Operation::dashboard_read("resident", "cards"),
            Command::Card { .. } => Operation::dashboard_read("resident", "card"),
            Command::Dashboard(origin, write) => dashboard::operation(origin, write),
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
            Command::Cards { include_ended } => {
                Outcome::Cards(Box::new(dashboard::cards(core.run()?, include_ended)?))
            }
            Command::Card { task_id, operator } => {
                Outcome::Value(dashboard::card(core, task_id, operator)?)
            }
            Command::Dashboard(_, write) => Outcome::Dashboard(dashboard::write(core, *write)?),
        })
    }

    fn dashboard_row(
        result: &Result<Outcome, crate::Error>,
        _target: &str,
        arguments: Value,
    ) -> Option<DashboardRow> {
        let written = match result {
            Ok(Outcome::Dashboard(written)) => Ok(written),
            Ok(_) => return None,
            Err(error) => Err(error),
        };
        dashboard::row(written, arguments)
    }
}

/// Run one resident command: authorize it, audit it and return its outcome.
pub fn exec(core: &Core, command: Command) -> Result<Outcome, crate::Error> {
    exec::run::<ResidentApp>(core, command)
}

#[cfg(test)]
mod tests;
