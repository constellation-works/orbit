//! The task app's dispatch: `TaskApp` and the entry points that run, admit and
//! audit a task command.

use orbit_common::OrbitError;
use orbit_types::task::TaskStatus;
use serde_json::Value;
use std::marker::PhantomData;

use super::contract::Request;
use super::{
    Command, DashboardOperation, Outcome, audit, decision, decision_dispatch, operation,
    publication, surface, task_lock_contention, web,
};
use crate::Core;
use crate::app::exec::{
    self, App, DashboardOrigin, DashboardRow, Operation, Session, SessionAudit,
};
use crate::migrate::task_bundle::export_tasks;
use crate::migrate::task_bundle::import_tasks;
use crate::migrate::task_bundle::reindex_tasks;

struct TaskApp<'a>(PhantomData<&'a ()>);

impl<'a> App for TaskApp<'a> {
    type Command = Command<'a>;

    type Outcome = Outcome;

    type Error = crate::Error;

    fn operation(command: &Command<'a>) -> Operation {
        surface::operation(command)
    }

    fn run(core: &Core, command: Command<'a>) -> Result<Outcome, crate::Error> {
        match command {
            Command::Operation(verb, input) => match input.request {
                Request::Tool(fields, call) => {
                    operation::dispatch(core.run()?, *call, verb, fields)
                        .map(|(value, persisted)| Outcome::ToolAnswer(value, persisted))
                }
                Request::Fields(fields) => surface::operation_fields(core, verb, fields),
                Request::Dashboard(write) => web::write(core.run()?, *write, core.caller()),
            },
            Command::Decision(verb, input) => match input.request {
                Request::Tool(fields, call) => {
                    decision_dispatch::dispatch(core.run()?, *call, verb, fields)
                        .map(|value| Outcome::ToolAnswer(value, None))
                }
                Request::Fields(fields) => surface::decision_fields(core, verb, fields),
                Request::Dashboard(write) => web::write(core.run()?, *write, core.caller()),
            },
            Command::Archive(archive) => surface::archive(core.run()?, archive),
            Command::Contention => task_lock_contention(core.stored()?, &[TaskStatus::Backlog])
                .map(Outcome::Contention),
            Command::RecheckBlocked { confirm } => surface::recheck_blocked(core.run()?, confirm),
            Command::SettleMerged(settle) => surface::settle_merged(core.run()?, settle),
            Command::Export {
                task_workspace,
                selection,
                output,
            } => export_tasks(core.base(), task_workspace.as_deref(), selection, &output)
                .map(Outcome::Exported),
            Command::Import {
                archive,
                task_workspace,
                on_conflict,
            } => import_tasks(
                core.base(),
                &archive,
                task_workspace.as_deref(),
                on_conflict,
            )
            .map(Outcome::Imported),
            Command::Reindex { task_workspace } => {
                reindex_tasks(core.base(), task_workspace.as_deref()).map(Outcome::Reindexed)
            }
            Command::Publication(command) => publication::run(core.base(), command),
            Command::Record(write) => web::write(core.run()?, *write, core.caller()),
            Command::Read(read) => web::read(core.run()?, read),
            Command::StandingAct(command) => surface::standing_act(core, command),
            Command::CouncilShow => decision::council_status(core.base())
                .map(|status| Outcome::Council(Box::new(status))),
            Command::CouncilReport => surface::council_report(core.run()?),
            Command::ActCheck { line, cwd } => {
                decision::check_allowed_line(core.base(), &line, &cwd)
                    .map(|check| Outcome::ActCheck(Box::new(check)))
            }
        }
    }

    fn exit_code(outcome: &Outcome) -> i32 {
        match outcome {
            Outcome::Reservation(value) if value["reserved"].as_bool() != Some(true) => 3,
            _ => 0,
        }
    }

    fn session_audit(command: &Command<'a>) -> Option<SessionAudit<Outcome>> {
        let write = match command {
            Command::Operation(_, input) | Command::Decision(_, input) => match &input.request {
                Request::Dashboard(write) => write.as_ref(),
                Request::Fields(_) | Request::Tool(..) => return None,
            },
            Command::Record(write) => write.as_ref(),
            _ => return None,
        };
        Some(audit::writer(write))
    }

    fn dashboard_row(
        _result: &Result<Outcome, crate::Error>,
        _target: &str,
        _arguments: Value,
    ) -> Option<DashboardRow> {
        // Admitted dashboard task writes record their `task.mutation` row via
        // `session_audit`; `dashboard.operations` records only refused
        // sessions.
        None
    }
}

/// A command answered another outcome than the one its surface renders.
pub(super) fn unexpected_outcome(expected: &str) -> crate::Error {
    OrbitError::Execution(format!(
        "task command answered an outcome other than {expected}"
    ))
}

/// Run one task command: authorize it, audit it, run it.
pub fn exec<'a>(core: &Core, command: Command<'a>) -> Result<Outcome, crate::Error> {
    exec::run::<TaskApp<'a>>(core, command)
}

/// Decide what `command` requires of `session` before workspace work. [`exec`]
/// decides the same requirement again.
pub fn admit(session: Session, command: &Command<'_>) -> Result<(), crate::Error> {
    exec::admit::<TaskApp<'_>>(session, command)
}

/// Decide what a governed dashboard task write requires of `session` before
/// request parsing or workspace work. [`exec`] decides the same requirement
/// again and records a refused session's audit row.
pub fn admit_dashboard(
    session: Session,
    operation: DashboardOperation,
) -> Result<(), crate::Error> {
    exec::admit_operation(session, &surface::dashboard_operation(operation))
}

/// Authorize a malformed dashboard request and record any session denial.
pub fn admit_malformed_dashboard(
    core: &Core,
    operation: DashboardOperation,
    target: String,
    origin: DashboardOrigin,
) -> Result<(), crate::Error> {
    let governed = surface::governed_dashboard_operation(operation);
    let operation = surface::dashboard_operation(operation).dashboard_row(
        governed,
        target,
        serde_json::json!({}),
        origin,
    );
    exec::admit_dashboard_request::<TaskApp<'_>>(core, &operation)
}
