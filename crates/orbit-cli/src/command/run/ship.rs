//! `orbit run ship` CLI entrypoint.

use clap::{Args, ValueEnum};
use orbit_core::Core;
use orbit_core::app::run::ShipSubmissionProfile;
use orbit_core::app::run::{Command, exec};
use orbit_core::app::run::{CompletionPolicy, ShipRunRequest};

use super::support;
use crate::command::{CommandOut, ExecuteCore};

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum ShipMode {
    Pr,
    Local,
}

impl ShipMode {
    pub(super) fn to_core(self) -> orbit_core::app::run::ShipMode {
        match self {
            ShipMode::Pr => orbit_core::app::run::ShipMode::Pr,
            ShipMode::Local => orbit_core::app::run::ShipMode::Local,
        }
    }
}

#[derive(Args)]
#[command(
    about = "Ship backlog or explicitly selected tasks through the gated task pipeline",
    override_usage = "orbit run ship [<TASK_ID>...] [OPTIONS]",
    after_help = concat!(
        "Named tasks can override readiness gates and ",
        "locks. Shipment is asynchronous; inspect with",
        " `orbit run show <RUN_ID>`.\n\nExamples:\n  orbi",
        "t run ship\n  orbit run ship T123\n  orbit run ",
        "ship T123 T456 --mode local\n  orbit run ship ",
        "T123 --base main\n  orbit run ship T123 --allo",
        "w-crew sol\n  orbit run ship T123 --complete\n ",
        " orbit run ship T123 --ignore-dependency-deli",
        "very\n  orbit run ship T123 --review before-la",
        "nding",
    ),
    after_long_help = concat!(
        "Examples:\n  orbit run ship\n  orbit run ship T",
        "123\n  orbit run ship T123 T456 --mode local\n ",
        " orbit run ship T123 --base main\n  orbit run ",
        "ship T123 --allow-crew sol\n  orbit run ship T",
        "123 --complete\n  orbit run ship T123 --ignore",
        "-dependency-delivery\n  orbit run ship T123 --",
        "review before-landing\n\nNamed tasks ship even ",
        "when a drain would wait on them (a pending\nsc",
        "heduled start, unassessed complexity, no cont",
        "ext files, or\ncontext locks another in-flight",
        " task holds); task history\nrecords which read",
        "iness gates and lock holders it overrode.\nShi",
        "pment is asynchronous: prints the run ID and ",
        "returns before\nthe work completes. Follow it ",
        "with `orbit run show <RUN_ID>`.\nDetails: the ",
        "orbit-orchestrate skill, references/orchestra",
        "tion-dispatch.md.\n\nDetails: the installed orb",
        "it skill reference `cli-command-details.md`.",
    )
)]
pub struct ShipCommand {
    /// Optional task IDs to seed explicit gated shipment. Omit for auto mode.
    #[arg(value_name = "TASK_ID", num_args = 0..)]
    pub task_ids: Vec<String>,
    /// Pipeline mode. Explicit selections ship as singletons
    /// (default: registry `ship_mode`, else `pr`).
    #[arg(short = 'm', long, value_enum)]
    pub mode: Option<ShipMode>,
    /// Base branch for shipment (default: registered workspace base branch,
    /// else `[workflow] base_branch`, else `main`).
    #[arg(short = 'b', long)]
    pub base: Option<String>,
    /// Authorize this run to finish delivery and move shipped tasks to `done`
    ///
    /// Without it, shipped tasks go to `review`. Default off; never approves
    /// `proposed` work.
    #[arg(long)]
    pub complete: bool,
    /// Restrict an explicit shipment to these configured crews
    /// (repeatable, comma-separated).
    #[arg(long = "allow-crew", value_name = "CREW", value_delimiter = ',')]
    pub allow_crew: Vec<String>,
    /// Add a review layer to this run when workspace policy applies none
    ///
    /// Only adds review. `before-landing` is recommended; `before-pr` is
    /// deprecated but still holds PR creation for a reviewer.
    #[arg(long, value_enum, value_name = "LAYER")]
    pub review: Option<orbit_types::workflow::ReviewLayer>,
    /// Skip the dependency-delivery check for the named tasks
    ///
    /// Use it when a done dependency's work reached the base under a commit
    /// message that carries no `[ORB-…]` marker, so the setup refuses it as
    /// undelivered.
    #[arg(long, requires = "task_ids")]
    pub ignore_dependency_delivery: bool,
    /// Require a systemd user scope for this run and every worker it starts
    ///
    /// Treats machine.worker_containment as strict for this invocation.
    #[arg(long)]
    pub strict_worker_containment: bool,
    /// Accepted for compatibility and has no effect: shipping named tasks
    /// always starts them, even before their scheduled time.
    #[arg(long, hide = true, requires = "task_ids")]
    pub ignore_schedule: bool,
    /// Token for this workspace's exclusive claim, when another operator holds
    /// one. Falls back to `ORBIT_WORKSPACE_CLAIM_TOKEN`.
    #[arg(long)]
    pub claim_token: Option<String>,
}

impl ShipCommand {
    fn completion(&self) -> CompletionPolicy {
        if self.complete {
            CompletionPolicy::Done
        } else {
            CompletionPolicy::Review
        }
    }
}

impl ExecuteCore for ShipCommand {
    fn execute(self, core: &Core) -> CommandOut {
        let receipt = exec(
            core,
            Command::ship(
                self.mode.map(ShipMode::to_core),
                ShipRunRequest {
                    base_branch: self.base.as_deref(),
                    task_ids: &self.task_ids,
                    completion: self.completion(),
                    allowed_crews: &self.allow_crew,
                    actor: None,
                    claim_token: self.claim_token.as_deref(),
                    trigger: orbit_types::workflow::JobRunTrigger::cli(),
                    strict_containment: self.strict_worker_containment,
                    review: self.review,
                    // Naming tasks is the operator's override of the drain's
                    // readiness gates; the run's task history records which.
                    operator_override: true,
                    ignore_dependency_delivery: self.ignore_dependency_delivery,
                    ..Default::default()
                },
                ShipSubmissionProfile::Cli,
            ),
        )?
        .value;
        support::ship_submission_payload(&receipt)
    }
}
