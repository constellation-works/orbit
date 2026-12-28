//! Operation declaration for `orbit run`.

use super::spec::{
    CommandOperation, RuntimeNeed, admin_meta, dispatch_run, observation_runtime_need,
};
use crate::command::run::{RunCommand, RunSubcommand};

pub(super) fn run_operation(command: &RunCommand) -> CommandOperation {
    let (subcommand, target_type, target_id, runtime_need) = match &command.command {
        RunSubcommand::Auto(_) => (
            "auto",
            Some("workflow"),
            Some("auto"),
            RuntimeNeed::Required,
        ),
        RunSubcommand::Ship(_) => (
            "ship",
            Some("workflow"),
            Some("ship"),
            RuntimeNeed::Required,
        ),
        RunSubcommand::TaskPilot(_) => (
            "task-pilot",
            Some("workflow"),
            Some("task-pilot"),
            RuntimeNeed::Required,
        ),
        RunSubcommand::Readiness(_) => (
            "readiness",
            Some("workspace"),
            Some("auto_readiness"),
            RuntimeNeed::ReadOnly,
        ),
        RunSubcommand::Profiles(_) => (
            "profiles",
            Some("host"),
            Some("resource_profiles"),
            RuntimeNeed::ReadOnly,
        ),
        RunSubcommand::History(args) => (
            "history",
            Some("job_run"),
            args.job_id.as_deref(),
            observation_runtime_need(args.no_reconcile, RuntimeNeed::ReadOnly),
        ),
        RunSubcommand::Show(args) => (
            "show",
            Some("job_run"),
            args.run_id.as_deref(),
            observation_runtime_need(args.no_reconcile, RuntimeNeed::ReadOnly),
        ),
        RunSubcommand::Logs(args) => (
            "logs",
            Some("job_run"),
            args.run_id.as_deref(),
            observation_runtime_need(args.no_reconcile, RuntimeNeed::Required),
        ),
        RunSubcommand::Events(args) => (
            "events",
            Some("job_run"),
            args.run_id.as_deref(),
            observation_runtime_need(args.no_reconcile, RuntimeNeed::Required),
        ),
        RunSubcommand::Trace(args) => (
            "trace",
            Some("job_run"),
            args.run_id.as_deref(),
            RuntimeNeed::Report,
        ),
        RunSubcommand::Settlements(args) => (
            "settlements",
            Some("execution_claim"),
            None,
            observation_runtime_need(args.no_reconcile, RuntimeNeed::Required),
        ),
        RunSubcommand::SettlementsHydrate(_) => (
            "settlements-hydrate",
            Some("execution_claim"),
            None,
            // It stores evidence, but promises to change no run.
            RuntimeNeed::RequiredNoReconcile,
        ),
        RunSubcommand::Cancel(args) => (
            "cancel",
            Some("job_run"),
            Some(args.run_id.as_str()),
            RuntimeNeed::Required,
        ),
        RunSubcommand::Concurrency(args) => (
            "concurrency",
            Some("job_run"),
            Some(args.run_id.as_str()),
            RuntimeNeed::Required,
        ),
        RunSubcommand::Extend(args) => (
            "extend",
            Some("job_run"),
            Some(args.run_id.as_str()),
            RuntimeNeed::Required,
        ),
        RunSubcommand::Job(args) => (
            "job",
            Some("job"),
            Some(args.job_id.as_str()),
            RuntimeNeed::Required,
        ),
    };
    CommandOperation::new(
        runtime_need,
        Some(admin_meta("run", Some(subcommand), target_type, target_id)),
        None,
        dispatch_run,
    )
    .reads_when(matches!(
        command.command,
        RunSubcommand::Readiness(_)
            | RunSubcommand::Profiles(_)
            | RunSubcommand::History(_)
            | RunSubcommand::Show(_)
            | RunSubcommand::Logs(_)
            | RunSubcommand::Events(_)
            | RunSubcommand::Settlements(_)
    ))
}
