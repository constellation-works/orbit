//! Operation declaration for `orbit task`.

use super::spec::{
    CommandOperation, RuntimeNeed, admin_meta, boxed_context_dispatch, dispatch_mismatch,
    task_operation,
};
use crate::command::Commands;
use crate::command::task::operation::retry_owner_workspace;
use crate::command::task::{
    TaskCommand, TaskInvocation, TaskPublicationSubcommand, TaskSubcommand,
};

pub(super) fn task_command_operation(command: &TaskCommand) -> CommandOperation {
    let (subcommand, target_type, target_id) = match &command.command {
        // The registry-derived task verbs take their runtime need,
        // audit metadata and id routing from the spec.
        TaskSubcommand::Operation(TaskInvocation::Registry(invocation)) => {
            let mut operation = task_operation(invocation, boxed_context_dispatch!(Task));
            operation.retry_owner_workspace =
                retry_owner_workspace(&command.command).map(ToOwned::to_owned);
            return operation;
        }
        TaskSubcommand::Operation(TaskInvocation::Contention(_)) => {
            ("locks-contention", None, None)
        }
        TaskSubcommand::Archive(args) => ("archive", Some("task"), Some(args.id.as_str())),
        TaskSubcommand::Export(_) => ("export", None, None),
        TaskSubcommand::Import(args) => (
            "import",
            None,
            Some(args.archive.to_str().unwrap_or_default()),
        ),
        TaskSubcommand::Publication(command) => match &command.command {
            TaskPublicationSubcommand::Publish(_) => {
                ("publication-publish", Some("workspace"), None)
            }
            TaskPublicationSubcommand::Status(_) => ("publication-status", Some("workspace"), None),
            TaskPublicationSubcommand::Inspect(_) => {
                ("publication-inspect", Some("publication"), None)
            }
            TaskPublicationSubcommand::Restore(_) => {
                ("publication-restore", Some("workspace"), None)
            }
        },
        TaskSubcommand::RecheckBlocked(_) => ("recheck-blocked", None, None),
        TaskSubcommand::SettleMerged(args) => (
            "settle-merged",
            args.id.as_ref().map(|_| "task"),
            args.id.as_deref(),
        ),
        TaskSubcommand::Reindex(_) => ("reindex", None, None),
    };
    let runtime_need = match &command.command {
        TaskSubcommand::RecheckBlocked(args) if !args.confirm => RuntimeNeed::ReadOnly,
        TaskSubcommand::Operation(TaskInvocation::Contention(_)) | TaskSubcommand::Export(_) => {
            RuntimeNeed::Report
        }
        TaskSubcommand::Publication(command)
            if matches!(
                command.command,
                TaskPublicationSubcommand::Status(_) | TaskPublicationSubcommand::Inspect(_)
            ) =>
        {
            RuntimeNeed::Report
        }
        // Every task verb here keeps cwd (or `--workspace`) as its
        // binding: only a read addressed by a globally unique ID can
        // be routed from the ID alone.
        _ => RuntimeNeed::Required,
    };
    // The task app's `exec` authorizes the command and writes
    // its audit row; the metadata here covers a refusal before
    // the command reaches it.
    let mut operation = CommandOperation::new(
        runtime_need,
        Some(admin_meta("task", Some(subcommand), target_type, target_id)),
        None,
        boxed_context_dispatch!(Task),
    );
    operation.retry_owner_workspace =
        retry_owner_workspace(&command.command).map(ToOwned::to_owned);
    operation.warn_unidentified_write = matches!(operation.runtime_need, RuntimeNeed::Required);
    operation.reads_when(match &command.command {
        TaskSubcommand::Operation(TaskInvocation::Contention(_)) => true,
        TaskSubcommand::Publication(command) => matches!(
            command.command,
            TaskPublicationSubcommand::Status(_) | TaskPublicationSubcommand::Inspect(_)
        ),
        TaskSubcommand::RecheckBlocked(args) => !args.confirm,
        _ => false,
    })
}
