//! The auto-task app: define, list, toggle, mint and recover auto-tasks.
//!
//! [`Command::Operation`] is a verb of the auto-task noun in the operation
//! registry (`orbit_common::governance::auto_task`) with its fields, named
//! and typed as the verb's spec declares; its [`Outcome`] carries the JSON
//! that spec documents.
//!
//! A registry command from a surface still runs through the generic tool
//! entry, which checks the fields against the spec, decides the tool row and
//! reaches the auto-task tool handler. The handler calls [`exec`] again from
//! inside that entry, and that call runs the flow.
//!
//! The dashboard's commands have no registry verb. Its listing read answers
//! the Auto-tasks panel's model; each of its writes is decided against its
//! dashboard operation and leaves the one `dashboard.operations` row that
//! write owes.
//!
//! Auto-tasks [ORB-10149]: dynamically-defined recurring task templates + one
//! generic scheduler.
//!
//! Every periodic need in orbit used to be bespoke code (qa-sweep, ship-sweep,
//! …). Auto-tasks replace that pattern with a primitive: a definition is a
//! YAML record ([`loader`]) under `.orbit/auto_tasks/` with a schedule, an
//! `enabled` toggle, a task template, and a dedupe policy. That directory is
//! per-user state, not a repository artifact. A single generic scheduler
//! (`scheduler`) fires the due, enabled definitions and mints tasks from
//! their templates — periodic work becomes data, not code. The host scheduler
//! tick runs the evaluator directly for each registered owner checkout.
//!
//! - [`loader`] — discover + parse definitions, fail-closed.
//! - [`schedule`] — due-math (cron reuses the routine machinery; interval is
//!   native), with catch-up collapse.
//! - `state` — host-local, workspace-scoped last-fired cursors.
//! - `scheduler` — the evaluator called by the host tick.
//! - `change_probe` — the `skip_if_unchanged` precondition's evidence. The
//!   `skip_unless_blocked_candidates` precondition reads the blocked-task
//!   triage's candidate rule (`app::task::triage_candidacy`).
//! - `retired` — shipped defaults a routine replaced, kept as provenance so
//!   `orbit workspace sync` retires their seeded copies.
//! - `demoted` — shipped defaults dropped for unproven yield, whose existing
//!   copies `orbit workspace sync` keeps as workspace-local definitions.
//! - `crud` — the shared add/list/show/update/mint domain surface.
//! - `job` — `auto-task:` job steps: freeze, observe, keyed admission,
//!   checkpoints, parking and the step-bound start guard (ORB-20158).
//! - `toggle` — the one toggle command; the tool, the checked operator
//!   control and the dashboard are its profiles.
//! - `schedule_edit` — the one schedule edit command; the ordinary update
//!   and the dashboard schedule editor are its profiles.
//! - `listing` — whether each listed definition fires here, and when: the
//!   one decision every list surface renders.
//! - `projection` — list-row documents for the ordinary tool, CLI markers,
//!   bounded MCP and HTTP, preserving each surface's field and text contract.
//! - `delete` — audited delete, and restore of a deleted shipped default.
//! - `mint` — manual mint admission (unconditional vs acknowledged) and
//!   surface receipt projections.
//! - `review_stop` — which shipped definitions are Orbit's own reviews, and
//!   the operator authority that switching one off or waiving a batch needs.
//! - `setting` — operator settings layered over bundled bodies, and the
//!   sync migration of settings-only forks.
//!
//! Tier: composing. Names: task, run, automation, plugin.

mod automation_port;
mod body_history;
mod change_probe;
mod completion;
mod crud;
mod dashboard;
mod delete;
mod demoted;
mod distributed_port;
mod job;
mod listing;
mod mint;
mod operation;
mod projection;
mod read;
mod retired;
mod review_stop;
mod schedule_display;
mod schedule_edit;
mod scheduler;
mod setting;
mod state;
mod toggle;

use orbit_common::OrbitError;
use orbit_common::governance::auto_task::AutoTaskVerb;
use orbit_types::workflow::AutoTaskSchedule;
use serde_json::{Value, json};
use std::borrow::Cow;

use super::exec::{self, App, DashboardOrigin, DashboardRow, Operation};
use super::tool_call;
use crate::Core;
use job::{observation as step_observation, step as job_step};

pub use super::tool_call::Input;
pub(crate) use crate::app::plugin::DEFAULT_AUTO_TASK_FILES;
pub(crate) use automation_port::AutomationPort;
pub(crate) use demoted::release_demoted_auto_tasks;
pub(crate) use distributed_port::DistributedPort;
pub(crate) use job::JobPort;
pub(crate) use job_step::{
    admit_step, checkpoint_branch, checkpoint_step_record, observe_step, park_run,
};
pub(crate) use retired::{RETIRED_AUTO_TASK_FILES, RetiredAutoTask, retire_replaced_auto_tasks};
pub(crate) use review_stop::{TaskPort, admit_switch_off};
pub use schedule_display::ScheduleDisplayState;
pub(crate) use scheduler::run_auto_task_scheduler_with_cache;
pub(crate) use setting::{
    AUTO_TASK_ASSET_KIND, bundled_run_failure_definition, classify_bundled_file,
    migrate_settings_only_forks,
};
// Surface re-exports: what the CLI, dashboard and composition name from this subject.
pub use crud::{
    AutoTaskAddParams, AutoTaskTemplatePatch, AutoTaskUpdateParams, auto_task_add,
    auto_task_add_with_operator_grant, auto_task_list, auto_task_mint, auto_task_show,
    auto_task_update, auto_task_update_tool_warnings,
};
pub use delete::{
    AutoTaskDeleteError, AutoTaskDeleteParams, AutoTaskDeleteProfile, AutoTaskDeleteRefusal,
    AutoTaskDeleteReport, auto_task_delete, auto_task_delete_command, auto_task_restore,
    project_auto_task_delete_receipt,
};
pub use listing::{
    AutoTaskListing, AutoTaskListingRow, AutoTaskSkip, auto_task_listing_state,
    auto_task_listing_state_lenient,
};
pub use loader::{
    AutoTaskCollection, AutoTaskLoadError, LoadedAutoTask, auto_tasks_dir, collect_auto_tasks,
    definition_path,
};
pub use mint::{
    AutoTaskMintError, AutoTaskMintProfile, AutoTaskMintRefusal, AutoTaskMintReport,
    UNCONDITIONAL_MINT_WARNING, project_auto_task_mint_receipt, validate_mint_acknowledgement,
};
pub use orbit_automation::auto_tasks::loader;
pub use orbit_automation::auto_tasks::schedule;
pub use projection::{AutoTaskListingProfile, project_auto_task_listing_row};
pub use schedule::{AutoTaskDueDecision, decide_due, validate_schedule};
pub use schedule_edit::{
    AutoTaskScheduleError, AutoTaskScheduleOutcome, AutoTaskScheduleProfile,
    auto_task_schedule_command,
};
pub use scheduler::{
    AutoTaskFireReport, AutoTaskSchedulerOutcome, ListedAutoTask, SchedulerOptions,
    auto_task_accepted_history, auto_task_inactive_plugin, auto_task_listing, listed_auto_task,
    open_auto_task_instance, open_auto_task_instances_from_tasks, run_auto_task_scheduler_at,
};
pub use setting::{
    AutoTaskBody, AutoTaskForkNotice, AutoTaskLayering, RUN_FAILURE_DEDUP_CONTRACT,
    RUN_FAILURE_DEDUP_PARAGRAPH, StaleAutoTaskContract, adopt_bundled_run_failure_contract,
    auto_task_layering, refuse_stale_auto_task_contract, stale_auto_task_contract,
    stale_run_failure_contract,
};
pub use state::{AutoTaskCursor, AutoTaskCursorState, cursor_state_path, cursor_store};
pub use toggle::{
    AutoTaskToggleError, AutoTaskToggleOutcome, AutoTaskToggleProfile, auto_task_toggle,
    auto_task_toggle_command,
};

#[cfg(feature = "test-support")]
pub(crate) use completion::test_support as completion_test_support;

/// Shipped defaults whose bundled body is `enabled: true`. Every default
/// currently ships disabled, and workspace sync refuses a bundled body that
/// breaks this. An operator's `orbit auto-task enable` or `disable` (the settings table)
/// or a forked body still decides for a workspace.
pub(crate) const ENABLED_BY_DEFAULT_AUTO_TASKS: &[&str] = &[];

/// Bundled bodies of demoted defaults that stay available as reference copies
/// without being seeded. A demoted default's workspace copy keeps its file; the
/// bundled body here serves only the bundled-contract checks and the adopt path
/// (`setting::bundled_run_failure_definition`,
/// `setting::stale_run_failure_contract`, `update --adopt-bundled-contract`).
/// Seeding and sync read [`DEFAULT_AUTO_TASK_FILES`] alone, so nothing here is
/// ever seeded. Each name here is also in
/// `orbit_config::DEMOTED_DEFAULT_AUTO_TASKS`.
pub(crate) const REFERENCE_AUTO_TASK_FILES: &[(&str, &str)] = &[(
    "run-failure-patterns",
    include_str!("../../../assets/auto_tasks/run-failure-patterns.yaml"),
)];

/// Placeholder the shipped delivery definitions carry for the workspace's
/// integration branch. Seeding renders it to the registered base branch, so a
/// `main`-based workspace never inherits a literal `agent-main` that no tick
/// can baseline against.
pub(crate) const BASE_BRANCH_PLACEHOLDER: &str = "__ORBIT_BASE_BRANCH__";

/// What the auto-task app can be asked to do.
pub enum Command {
    /// One registry verb and the fields it is called with.
    Operation(AutoTaskVerb, Input),
    /// The CLI `orbit auto-task list` read, keeping full definition records.
    CliList {
        /// Also list definitions whose seeding plugin is off here.
        include_inactive_plugins: bool,
    },
    /// An operator-acknowledged unconditional mint from the guarded MCP mode.
    AcknowledgedMint {
        /// The definition's name.
        name: String,
        /// The workspace selector echoed in the guarded receipt.
        workspace: String,
        /// Whether the caller confirmed unconditional minting.
        acknowledge_unconditional: bool,
    },
    /// Read the Auto-tasks panel's listing.
    Listing {
        /// Also list definitions whose seeding plugin is off here.
        include_inactive_plugins: bool,
    },
    /// One write from a dashboard session, and where the request came from.
    Dashboard(DashboardOrigin, DashboardWrite),
}

/// One auto-task write the dashboard sends.
pub enum DashboardWrite {
    /// Create a definition from the structured add fields.
    Create {
        /// The fields auto-task add accepts.
        fields: Value,
        /// The definition's initial enabled state.
        enabled: Option<bool>,
    },
    /// Set a definition's `enabled` flag, compared with the observed one.
    Toggle {
        /// The definition's name.
        name: String,
        /// The raw flag the browser observed.
        expected_enabled: bool,
        /// The requested state.
        enabled: bool,
    },
    /// Mint one task from a definition, whatever its schedule says.
    Mint {
        /// The definition's name.
        name: String,
        /// Whether the request acknowledged unconditional minting.
        acknowledge_unconditional: bool,
    },
    /// Replace a definition's schedule, compared with the observed one.
    Schedule {
        /// The definition's name.
        name: String,
        /// The schedule the browser observed.
        expected_schedule: Box<AutoTaskSchedule>,
        /// The requested schedule.
        schedule: Box<AutoTaskSchedule>,
    },
    /// A schedule edit whose body named its definition but did not decode.
    /// Only a refused session is recorded; an admitted one does nothing.
    UndecodedSchedule {
        /// The definition's name.
        name: String,
        /// The audit arguments read from the undecoded body.
        arguments: Value,
    },
    /// Remove a definition, its cursor and its delivery-consumer state.
    Delete(AutoTaskDeleteParams),
}

/// The Auto-tasks panel's listing.
pub struct Listing {
    /// One row per listed definition.
    pub definitions: Vec<Value>,
    /// Definitions whose seeding plugin is off here, listed or not.
    pub inactive_plugin_count: usize,
    /// Why the host cursor state could not be read.
    pub cursor_state_error: Option<String>,
    /// Definition files that failed to load.
    pub load_errors: Vec<AutoTaskLoadError>,
    /// Why this workspace's role cannot write tasks, when it cannot.
    pub role_refusal: Option<String>,
}

/// What an admitted dashboard write did. Each carries the result the
/// runtime's own command answered with.
pub enum DashboardWritten {
    /// The created definition.
    Created(Result<Value, OrbitError>),
    /// What the toggle did.
    Toggled(Result<AutoTaskToggleOutcome, AutoTaskToggleError>),
    /// What the manual mint created, or why it was refused or failed.
    Minted(Result<Box<AutoTaskMintReport>, AutoTaskMintError>),
    /// What the schedule edit did.
    Scheduled(Result<AutoTaskScheduleOutcome, AutoTaskScheduleError>),
    /// The session may edit schedules; the undecoded body was not applied.
    ScheduleAdmitted,
    /// What the delete removed.
    Deleted(Result<Box<AutoTaskDeleteReport>, AutoTaskDeleteError>),
}

/// What a command produced.
pub enum Outcome {
    /// The JSON a registry verb's spec documents.
    Value(Value),
    /// The listing.
    Listing(Box<Listing>),
    /// What a dashboard write did.
    Dashboard(Box<DashboardWritten>),
}

impl Outcome {
    /// The JSON a registry verb answered with; null otherwise.
    pub fn into_value(self) -> Value {
        match self {
            Self::Value(value) => value,
            Self::Listing(_) | Self::Dashboard(_) => Value::Null,
        }
    }
}

struct AutoTaskApp;

impl App for AutoTaskApp {
    type Command = Command;

    type Outcome = Outcome;

    type Error = crate::Error;

    fn operation(command: &Command) -> Operation {
        match command {
            // The generic tool entry decides the tool row.
            Command::Operation(verb, input) => {
                let operation = Operation::of(*verb, &input.fields).without_tool_row();
                match verb {
                    AutoTaskVerb::Toggle => {
                        operation.subcommand(match input.fields["state"].as_str() {
                            Some("on") => "enable",
                            Some("off") => "disable",
                            _ => "toggle",
                        })
                    }
                    _ => operation,
                }
            }
            Command::CliList {
                include_inactive_plugins,
            } => Operation::of(
                AutoTaskVerb::List,
                &json!({ "include_inactive_plugins": include_inactive_plugins }),
            ),
            Command::AcknowledgedMint {
                name,
                acknowledge_unconditional,
                ..
            } => Operation::of(AutoTaskVerb::Mint, &json!({ "name": name }))
                .arguments(&json!({ "acknowledge_unconditional": acknowledge_unconditional })),
            Command::Listing { .. } => Operation::dashboard_read("auto-task", "listing"),
            Command::Dashboard(origin, write) => dashboard::operation(origin, write),
        }
    }

    fn run(core: &Core, command: Command) -> Result<Outcome, crate::Error> {
        Ok(match command {
            Command::Operation(verb, input) => Outcome::Value(tool_call::run(
                core,
                verb,
                input,
                |_runtime, input, caller| operation::dispatch(core, verb, input, caller),
            )?),
            Command::CliList {
                include_inactive_plugins,
            } => Outcome::Value(operation::list_rows(
                core.run()?,
                include_inactive_plugins,
                AutoTaskListingProfile::Cli,
            )?),
            Command::AcknowledgedMint {
                name,
                workspace,
                acknowledge_unconditional,
            } => {
                let report = mint::auto_task_mint_command(
                    core,
                    &name,
                    mint::AutoTaskMintAdmission::Acknowledged(acknowledge_unconditional),
                )?;
                Outcome::Value(mint::project_auto_task_mint_receipt(
                    core,
                    &report,
                    AutoTaskMintProfile::Acknowledged {
                        workspace: &workspace,
                    },
                )?)
            }
            Command::Listing {
                include_inactive_plugins,
            } => Outcome::Listing(Box::new(dashboard::listing(
                core.run()?,
                include_inactive_plugins,
            )?)),
            Command::Dashboard(_, write) => {
                Outcome::Dashboard(Box::new(dashboard::write(core, write)?))
            }
        })
    }

    fn dashboard_row(
        result: &Result<Outcome, crate::Error>,
        _target: &str,
        arguments: Value,
    ) -> Option<DashboardRow> {
        let written = match result {
            Ok(Outcome::Dashboard(written)) => Ok(written.as_ref()),
            Ok(_) => return None,
            Err(error) => Err(error),
        };
        dashboard::row(written, arguments)
    }
}

/// Run one auto-task command: authorize it, audit it and return its outcome.
pub fn exec(core: &Core, command: Command) -> Result<Outcome, crate::Error> {
    exec::run::<AutoTaskApp>(core, command)
}

/// Render one embedded default against the workspace's base branch. Defaults
/// without the placeholder are returned as shipped.
pub(crate) fn render_default_auto_task<'a>(content: &'a str, base_branch: &str) -> Cow<'a, str> {
    if content.contains(BASE_BRANCH_PLACEHOLDER) {
        Cow::Owned(content.replace(BASE_BRANCH_PLACEHOLDER, base_branch))
    } else {
        Cow::Borrowed(content)
    }
}

#[cfg(test)]
mod tests;
