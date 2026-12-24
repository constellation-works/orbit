//! Operation declaration for `orbit workspace`.

use super::spec::{BesideRunBroker, CommandOperation, RuntimeNeed, admin_meta, dispatch_workspace};
use crate::command::workspace::{
    WorkspaceCommand, WorkspacePublicationSubcommand, WorkspaceSourceRemoteSubcommand,
    WorkspaceSubcommand,
};

pub(super) fn workspace_operation(command: &WorkspaceCommand) -> CommandOperation {
    // `app::workspace::exec` authorizes the governed `remove` and confirmed
    // `teardown`, so no governed operation is declared here.
    let (subcommand, runtime_need) = match &command.command {
        WorkspaceSubcommand::Init(_) => ("init", RuntimeNeed::Forbidden),
        WorkspaceSubcommand::Sync(_) => ("sync", RuntimeNeed::Forbidden),
        WorkspaceSubcommand::Rebind(_) => ("rebind", RuntimeNeed::Forbidden),
        WorkspaceSubcommand::List(_) => ("list", RuntimeNeed::HostReadOnly),
        WorkspaceSubcommand::Show(_) => ("show", RuntimeNeed::HostReadOnly),
        // The readiness report changes no durable state (STD-01
        // §R31): it opens the write-free runtime, as bare `orbit
        // doctor` does, and writes no invocation audit row.
        WorkspaceSubcommand::Readiness(_) => {
            return CommandOperation::new(RuntimeNeed::Inspection, None, None, dispatch_workspace)
                .beside_run_broker(BesideRunBroker::Reads);
        }
        WorkspaceSubcommand::SourceRemote(command) => match &command.command {
            WorkspaceSourceRemoteSubcommand::Show(_) => ("source-remote-show", RuntimeNeed::Report),
            WorkspaceSourceRemoteSubcommand::Rebind(_) => {
                ("source-remote-rebind", RuntimeNeed::Required)
            }
        },
        WorkspaceSubcommand::ShipMode(_) => ("ship-mode", RuntimeNeed::Required),
        WorkspaceSubcommand::Role(_) => ("role", RuntimeNeed::Required),
        WorkspaceSubcommand::Publication(command) => match &command.command {
            WorkspacePublicationSubcommand::Bind(_) => ("publication-bind", RuntimeNeed::Required),
            WorkspacePublicationSubcommand::Show(_) => ("publication-show", RuntimeNeed::Report),
            WorkspacePublicationSubcommand::Rebind(_) => {
                ("publication-rebind", RuntimeNeed::Required)
            }
            WorkspacePublicationSubcommand::Remove(_) => {
                ("publication-remove", RuntimeNeed::Required)
            }
        },
        WorkspaceSubcommand::Remove(_) => ("remove", RuntimeNeed::Required),
        WorkspaceSubcommand::Rename(args) => (
            "rename",
            RuntimeNeed::SelectedWorkspace {
                selector: args.workspace.clone(),
            },
        ),
        WorkspaceSubcommand::Teardown(_) => ("teardown", RuntimeNeed::Required),
    };
    let mut operation = CommandOperation::new(
        runtime_need,
        Some(admin_meta(
            "workspace",
            Some(subcommand),
            Some("workspace"),
            None,
        )),
        None,
        dispatch_workspace,
    );
    operation.workspace_rebind = matches!(&command.command, WorkspaceSubcommand::Rebind(_));
    operation.beside_run_broker = match &command.command {
        WorkspaceSubcommand::List(_)
        | WorkspaceSubcommand::Show(_)
        | WorkspaceSubcommand::Readiness(_) => BesideRunBroker::Reads,
        WorkspaceSubcommand::SourceRemote(command) => match &command.command {
            WorkspaceSourceRemoteSubcommand::Show(_) => BesideRunBroker::Reads,
            WorkspaceSourceRemoteSubcommand::Rebind(_) => BesideRunBroker::Refused { tool: None },
        },
        WorkspaceSubcommand::Publication(command) => match &command.command {
            WorkspacePublicationSubcommand::Show(_) => BesideRunBroker::Reads,
            WorkspacePublicationSubcommand::Bind(_)
            | WorkspacePublicationSubcommand::Rebind(_)
            | WorkspacePublicationSubcommand::Remove(_) => BesideRunBroker::Refused { tool: None },
        },
        // Each writes a checkout's `.orbit` or the host registry,
        // whatever root it names.
        WorkspaceSubcommand::Init(_)
        | WorkspaceSubcommand::Sync(_)
        | WorkspaceSubcommand::Rebind(_) => BesideRunBroker::RefusedOnHost,
        WorkspaceSubcommand::ShipMode(_)
        | WorkspaceSubcommand::Role(_)
        | WorkspaceSubcommand::Remove(_)
        | WorkspaceSubcommand::Rename(_)
        | WorkspaceSubcommand::Teardown(_) => BesideRunBroker::Refused { tool: None },
    };
    operation
}
