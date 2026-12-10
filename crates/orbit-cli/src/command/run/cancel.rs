//! `orbit run cancel` — terminalize a pending, running or retrying job run [ORB-10070].

use clap::Args;
use orbit_core::Core;
use orbit_core::app::run::{Command, exec};
use orbit_core::app::run::{JobRunCancelOutcome, JobRunCancelResultProfile};

use crate::command::{CommandOut, ExecuteCore, Payload, require_confirmation};

#[derive(Args)]
#[command(
    about = "Cancel a job run, or report its existing terminal outcome",
    after_help = "Stops a pending, running or retrying run and marks it cancelled. Without \
                  --confirm it changes nothing. A finished run reports `already_terminal`. A \
                  cancelled task leaf returns its task to the backlog unless `--block`, or \
                  `review` if its delivery landed. Exits 1 if a stop cannot be confirmed.\n\n\
                  Examples:\n  \
                  orbit run cancel jrun-20260706-0120-2 --confirm\n  \
                  orbit run cancel jrun-20260706-0120-2 --confirm --block \
                  --reason \"needs review\"\n  \
                  orbit run cancel jrun-20260706-0120-2 --confirm --force \
                  --reason \"host maintenance\"\n  \
                  orbit run cancel jrun-20260706-0120-2 --confirm --json",
    after_long_help = "Stops a pending, running or retrying run, releases its task reservations \
                       and marks it `cancelled`. Without --confirm it changes nothing. A finished \
                       run reports `already_terminal`. Exits 1 if a stop cannot be confirmed.\n\n\
                       A cancelled task leaf's task ends in one of three states:\n  \
                       - backlog (default): returned with the cancellation reason, its candidate \
                       kept for a later resume\n  \
                       - review: an owner-local task whose delivery already landed, as a local \
                       fast-forward or a merged pull request on its delivery branch\n  \
                       - blocked (`--block`): kept for manual recovery, even when its delivery \
                       landed\n\n\
                       A pull drain's released claims always return to the owner's \
                       backlog, even under `--block`, which only affects the stopped \
                       leaves' local tasks. A pull drain waits for \
                       launched leaves unless `--force`. What `--force` also stops: installed \
                       orbit-orchestrate skill `references/workflows-cancel-and-diagnose.md`.\n\n\
                       Examples:\n  \
                       orbit run cancel jrun-20260706-0120-2 --confirm\n  \
                       orbit run cancel jrun-20260706-0120-2 --confirm --block \
                       --reason \"needs review\"\n  \
                       orbit run cancel jrun-20260706-0120-2 --confirm --force \
                       --reason \"host maintenance\"\n  \
                       orbit run cancel jrun-20260706-0120-2 --confirm --json"
)]
pub struct RunCancelArgs {
    /// Job run ID to cancel
    pub run_id: String,

    /// Confirm process termination and irreversible run terminalization
    #[arg(long)]
    pub confirm: bool,

    /// Optional reason recorded with the cancellation audit event
    #[arg(long)]
    pub reason: Option<String>,

    /// Do not wait for a drain's in-flight leaves: stop them too, returning a
    /// pull drain's claims to the owner's backlog
    #[arg(long)]
    pub force: bool,

    /// Keep a cancelled task leaf blocked instead of returning it to the backlog or review
    #[arg(long)]
    pub block: bool,
}

impl ExecuteCore for RunCancelArgs {
    fn execute(self, core: &Core) -> CommandOut {
        require_confirmation(self.confirm, "run cancellation")?;
        let result = exec(
            core,
            Command::cancel(&self.run_id, self.reason.as_deref(), self.force, self.block),
        )?
        .value;
        let doc = result.to_json(JobRunCancelResultProfile::Cli);
        let mut lines = Vec::new();
        if result.outcome == JobRunCancelOutcome::Cancelling {
            lines.push(format!(
                "cancelling job run {}: waiting for {} leaves; it ends `cancelled` once they \
                 finish and settle (`--force` stops them instead)",
                result.run_id,
                result.waiting_leaves.len()
            ));
            lines.extend(
                result
                    .waiting_leaves
                    .iter()
                    .map(|leaf| format!("  {}", leaf.describe())),
            );
        } else if result.outcome == JobRunCancelOutcome::AlreadyTerminal {
            lines.push(format!(
                "job run {} was already terminal ({})",
                result.run_id, result.final_state
            ));
        } else {
            lines.push(format!(
                "cancelled job run {} ({} -> {})",
                result.run_id, result.previous_state, result.final_state
            ));
        }
        if let Some(outcome) = &result.signal_outcome {
            lines.push(format!("owner process signal outcome: {outcome}"));
        }
        if !result.forced_runs.is_empty() {
            lines.push(format!(
                "stopped with --force: {}",
                result.forced_runs.join(", ")
            ));
        }
        if result.provider_processes_stopped > 0 {
            lines.push(format!(
                "provider processes stopped: {}",
                result.provider_processes_stopped
            ));
        }
        lines.extend(super::support::pull_settlement_lines(
            &result.pull_settlements,
        ));
        if result.unstopped_leaves.is_empty() && result.unstopped_children.is_empty() {
            return Ok(Payload::detail(doc, lines.join("\n")).into());
        }
        // The parent is cancelled, but any unconfirmed leaf or detached
        // child makes the forced request incomplete.
        if !result.unstopped_leaves.is_empty() {
            lines.push(format!(
                "not stopped with --force ({} leaves; their claims stay with the owner):",
                result.unstopped_leaves.len()
            ));
            lines.extend(
                result
                    .unstopped_leaves
                    .iter()
                    .map(|leaf| format!("  {}", leaf.describe())),
            );
        }
        if !result.unstopped_children.is_empty() {
            lines.push(format!(
                "not stopped with --force ({} detached children):",
                result.unstopped_children.len()
            ));
            lines.extend(
                result
                    .unstopped_children
                    .iter()
                    .map(|child| format!("  {}", child.describe())),
            );
        }
        Ok(Payload::detail(doc, lines.join("\n"))
            .with_exit_code(1)
            .into())
    }
}
