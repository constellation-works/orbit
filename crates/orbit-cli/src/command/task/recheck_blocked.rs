use clap::Args;
use orbit_core::Core;
use orbit_core::app::task::InfraBlockedTask;
use orbit_core::app::task::TransientInfraBlockedTask;
use orbit_core::app::task::{self, Command, Outcome, Rechecked};
use serde_json::{Value, json};

use crate::command::{CommandOut, ExecuteCore, Payload};

/// `orbit task recheck-blocked` — re-check tasks blocked by a missing provider
/// launcher or by transient infrastructure, and requeue the cleared ones.
#[derive(Args)]
#[command(
    after_help = "Only blocks caused by a missing provider launcher or by transient \
                  infrastructure are re-checked; a task blocked by its own failure stays \
                  blocked. Without --confirm this only reports.\n\n\
                  Examples:\n  \
                  orbit task recheck-blocked            # list infra-blocked tasks and whether each still reproduces\n  \
                  orbit task recheck-blocked --confirm  # return the cleared ones to backlog, with a history note",
    after_long_help = "Only blocks caused by a missing provider launcher or by transient \
                       infrastructure (a busy lock, a locked task store) are re-checked; a task \
                       blocked by its own failure stays blocked. Without --confirm this only \
                       reports. A human's comment or write after the block, or a publication \
                       that did not authenticate, leaves the task for `orbit task requeue`.\n\n\
                       When a cleared block is requeued, and how many times: installed \
                       orbit-orchestrate skill `references/orchestration-failed-runs.md`.\n\n\
                       Examples:\n  \
                       orbit task recheck-blocked            # list infra-blocked tasks and whether each still reproduces\n  \
                       orbit task recheck-blocked --confirm  # return the cleared ones to backlog, with a history note"
)]
pub struct TaskRecheckBlockedArgs {
    /// Return the cleared tasks to backlog. Without it, only report.
    #[arg(long)]
    pub confirm: bool,
}

impl ExecuteCore for TaskRecheckBlockedArgs {
    fn execute(self, core: &Core) -> CommandOut {
        let Rechecked {
            found,
            transient,
            requeued,
            transient_requeued,
        } = task::exec(
            core,
            Command::RecheckBlocked {
                confirm: self.confirm,
            },
        )
        .and_then(Outcome::into_rechecked)?;
        let is_transient_requeued = |blocked: &TransientInfraBlockedTask| {
            transient_requeued
                .iter()
                .any(|task| task.task_id == blocked.task_id)
        };
        let is_requeued = |blocked: &InfraBlockedTask| {
            requeued.iter().any(|task| task.task_id == blocked.task_id)
        };

        let rows: Vec<Value> = found
            .iter()
            .map(|blocked| {
                json!({
                    "task_id": blocked.task_id,
                    "title": blocked.title,
                    "blocked_at": blocked.blocked_at.to_rfc3339(),
                    "run_id": blocked.run_id,
                    "program": blocked.program,
                    "provider": blocked.provider,
                    "launcher": blocked.launcher.as_ref().map(|path| path.display().to_string()),
                    "requeued": is_requeued(blocked),
                })
            })
            .collect();
        let transient_rows: Vec<Value> = transient
            .iter()
            .map(|blocked| {
                json!({
                    "task_id": blocked.task_id,
                    "title": blocked.title,
                    "blocked_at": blocked.blocked_at.to_rfc3339(),
                    "run_id": blocked.run_id,
                    "failed_step_id": blocked.failed_step_id,
                    "class": blocked.class.as_str(),
                    "pull_request": blocked.pull_request,
                    "cleared": blocked.cleared,
                    "requeues": blocked.requeues,
                    "exhausted": blocked.exhausted,
                    "held": blocked.held,
                    "requeued": is_transient_requeued(blocked),
                })
            })
            .collect();
        let doc = json!({
            "confirm": self.confirm,
            "infra_blocked": rows,
            "transient_infra_blocked": transient_rows,
            "requeued": requeued.len() + transient_requeued.len(),
        });

        let mut lines: Vec<String> = found
            .iter()
            .map(|blocked| {
                let outcome = match (&blocked.launcher, is_requeued(blocked)) {
                    (Some(path), true) => format!("requeued; now resolves at {}", path.display()),
                    (Some(path), false) if self.confirm => format!(
                        "left blocked; resolves at {} but the block changed since the scan",
                        path.display()
                    ),
                    (Some(path), false) => format!("cleared; resolves at {}", path.display()),
                    (None, _) => "still missing".to_string(),
                };
                format!(
                    "{}  `{}` for provider `{}`: {outcome}",
                    blocked.task_id, blocked.program, blocked.provider
                )
            })
            .collect();
        let cleared = found
            .iter()
            .filter(|blocked| blocked.launcher.is_some())
            .count();
        lines.extend(transient.iter().map(|blocked| {
            let outcome = if is_transient_requeued(blocked) {
                "requeued onto its candidate".to_string()
            } else if blocked.exhausted {
                format!(
                    "left blocked; requeued {} time(s) already — `orbit task requeue` decides now",
                    blocked.requeues
                )
            } else if let Some(held) = &blocked.held {
                format!("left blocked; {held}")
            } else if !blocked.cleared {
                "still reproduces".to_string()
            } else if self.confirm {
                "left blocked; the task changed, its lock is held, or its publication did not authenticate".to_string()
            } else {
                "cleared".to_string()
            };
            format!(
                "{}  transient infrastructure ({}) at step `{}`: {outcome}",
                blocked.task_id,
                blocked.class.as_str(),
                blocked.failed_step_id
            )
        }));
        let transient_cleared = transient
            .iter()
            .filter(|blocked| blocked.cleared && !blocked.exhausted && blocked.held.is_none())
            .count();
        lines.extend(summary_lines(
            BlockClassSummary {
                found: found.len(),
                cleared,
                requeued: requeued.len(),
            },
            BlockClassSummary {
                found: transient.len(),
                cleared: transient_cleared,
                requeued: transient_requeued.len(),
            },
            self.confirm,
        ));
        Ok(Payload::detail(doc, lines.join("\n")).into())
    }
}

/// Counts for one recheck-block class, for its closing summary line.
struct BlockClassSummary {
    found: usize,
    cleared: usize,
    requeued: usize,
}

/// Closing summary lines covering both block classes: with neither class
/// found and no `--confirm`, one line says so; otherwise one line per
/// class, and under `--confirm` each class reports its numeric counts.
fn summary_lines(
    infra: BlockClassSummary,
    transient: BlockClassSummary,
    confirm: bool,
) -> Vec<String> {
    if infra.found == 0 && transient.found == 0 && !confirm {
        return vec![
            "no task is blocked by a missing provider launcher or transient infrastructure"
                .to_string(),
        ];
    }
    vec![
        transient_summary_line(&transient, confirm),
        infra_summary_line(&infra, confirm),
    ]
}

fn infra_summary_line(infra: &BlockClassSummary, confirm: bool) -> String {
    if infra.found == 0 {
        return if confirm {
            "0 infra-blocked task(s); 0 returned to backlog".to_string()
        } else {
            "no task is blocked by a missing provider launcher".to_string()
        };
    }
    if confirm {
        format!(
            "{} infra-blocked task(s); {} returned to backlog",
            infra.found, infra.requeued
        )
    } else if infra.cleared > 0 {
        format!(
            "{} infra-blocked task(s); {} cleared — run with --confirm to return them to backlog",
            infra.found, infra.cleared
        )
    } else {
        format!(
            "{} infra-blocked task(s); none cleared — install the launcher (see `orbit doctor providers`) and re-run",
            infra.found
        )
    }
}

fn transient_summary_line(transient: &BlockClassSummary, confirm: bool) -> String {
    if transient.found == 0 {
        return if confirm {
            "0 transient-infra-blocked task(s); 0 returned to backlog".to_string()
        } else {
            "no task is blocked by transient infrastructure".to_string()
        };
    }
    if confirm {
        format!(
            "{} transient-infra-blocked task(s); {} returned to backlog",
            transient.found, transient.requeued
        )
    } else if transient.cleared > 0 {
        format!(
            "{} transient-infra-blocked task(s); {} cleared — run with --confirm to return them to backlog",
            transient.found, transient.cleared
        )
    } else {
        format!(
            "{} transient-infra-blocked task(s); none cleared",
            transient.found
        )
    }
}
