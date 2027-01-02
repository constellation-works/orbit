use super::spec::*;
use crate::command::decision::{DecisionCommand, DecisionSubcommand};

/// The operation of one `orbit decision` command: registry-derived, except
/// the operator's `act` and `council` groups.
pub(super) fn decision_operation(command: &DecisionCommand) -> CommandOperation {
    let (subcommand, target, id, reads, host_state) = match &command.command {
        DecisionSubcommand::Operation(invocation) => {
            return registry_operation(invocation, dispatch_decision);
        }
        DecisionSubcommand::Act(act) => (
            format!("act-{}", act.command.name()),
            "standing_act",
            act.command.id().map(|id| id.to_string()),
            act.command.reads(),
            true,
        ),
        DecisionSubcommand::Council(council) => (
            format!("council-{}", council.command.name()),
            "routine",
            None,
            council.command.reads(),
            false,
        ),
    };
    CommandOperation::new(
        // A standing act is the host's, so its reads need no workspace; the
        // council's switch and record are the workspace's.
        match (reads, host_state) {
            (true, true) => RuntimeNeed::HostReadOnly,
            (true, false) => RuntimeNeed::ReadOnly,
            (false, _) => RuntimeNeed::Required,
        },
        Some(admin_meta(
            "decision",
            Some(&subcommand),
            Some(target),
            id.as_deref(),
        )),
        None,
        dispatch_decision,
    )
    .beside_run_broker(if reads {
        BesideRunBroker::Reads
    } else {
        BesideRunBroker::refused_without_tool()
    })
}
