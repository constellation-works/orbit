//! The stateless scheduler tick invoked by `orbit clock tick`.

use clap::Args;
use orbit_cmd::registry_routines::{run_sweep, run_sweep_at};
use orbit_cmd::registry_runtime::RegisteredRuntimeFactory;
use orbit_common::Env;
use orbit_common::OrbitError;
use orbit_core::app::routine::{
    AutoTaskSweepReport, ExternalMergeSweepReport, PassTimer, RoutineSweepReport, SweepOptions,
    SweepOutcome, clock_unit_drift_warning,
};
use orbit_types::workflow::automation::members::BatchMember;
use serde_json::json;
use std::ffi::OsStr;
use std::path::Path;

use crate::command::{Block, CommandOut, Payload};
use crate::output::common::render::detail_text;
use crate::output::common::render::emit_failure_line;
use crate::output::common::sink::OutputMode;

#[derive(Args)]
#[command(
    about = "Evaluate due routines and auto-tasks on this host",
    after_help = "Evaluates due routines and auto-tasks. By default only noteworthy rows \
                  print. `--dry-run` dispatches nothing, but it still persists checkout \
                  validation. Pass the global `--workspace` to evaluate one workspace.\n\n\
                  Examples:\n  \
                  orbit clock tick --json\n  \
                  orbit clock tick --dry-run",
    after_long_help = "Evaluates due routines and auto-tasks on this host. Due routines \
                       dispatch normal runs; due auto-tasks mint tasks in-process. The OS \
                       clock invokes this pass. By default only noteworthy rows print; \
                       `--verbose` prints every row. `--dry-run` dispatches nothing, but it \
                       still persists checkout validation and opens the scheduler store. Pass \
                       the global `--workspace` to evaluate one workspace.\n\n\
                       Which checkouts a tick loads: installed orbit-setup skill \
                       `references/automation-scheduler.md`.\n\n\
                       Examples:\n  \
                       orbit clock tick --json\n  \
                       orbit --workspace <name> clock tick --dry-run --verbose"
)]
pub(crate) struct ClockTickArgs {
    /// Report what would fire without dispatching or minting it
    #[arg(long)]
    pub dry_run: bool,
    /// Print every routine and auto-task row, including skipped/not-due ones.
    #[arg(long)]
    pub verbose: bool,
}

impl ClockTickArgs {
    pub fn execute_without_runtime(
        self,
        root_override: Option<&Path>,
        workspace_selector: Option<&str>,
        env: &Env,
        output_mode: OutputMode,
    ) -> CommandOut {
        let options = SweepOptions {
            dry_run: self.dry_run,
            ..SweepOptions::default()
        };
        let workspace_selector = workspace_selector
            .map(str::trim)
            .filter(|selector| !selector.is_empty());
        // The scheduled pass runs the program the unit names, so this only
        // fires for a hand-run pass from another install — which is exactly
        // the evidence that unattended ticks are using a different binary.
        let drift_warning = clock_unit_drift_warning();
        let machine = matches!(output_mode, OutputMode::Json | OutputMode::Ndjson);
        // Table and plain modes warn before the pass, as they always have. A
        // machine mode owes stderr one JSON object when the pass fails (STD-01
        // R19), so there the warning waits for a pass that exits 0.
        if !machine && let Some(warning) = &drift_warning {
            eprintln!("{warning}");
        }

        let mut timer = PassTimer::start();
        let outcome = match run_sweep_for_selected_root(
            root_override,
            workspace_selector,
            options,
            env,
            &mut timer,
        ) {
            Ok(outcome) => outcome,
            Err(error) => {
                // A failed pass has no report to render, but still says where
                // its time went to a human reader and the scheduler's log.
                emit_failure_line(&timer.timing(0).to_string(), output_mode);
                return Err(error);
            }
        };

        if let Some(row) = &outcome.no_workspace_loaded {
            eprintln!("{}", detail_text(&row.to_string()));
        } else {
            for error in &outcome.load_errors {
                let path = error
                    .path
                    .as_ref()
                    .map(|path| format!(" ({})", path.display()))
                    .unwrap_or_default();
                eprintln!(
                    "{}",
                    detail_text(&format!(
                        "load error [{}]{}: {}",
                        error.source_workspace, path, error.message
                    ))
                );
            }
        }

        let output = self.output(&outcome);
        if machine
            && output.exit_code() == 0
            && let Some(warning) = &drift_warning
        {
            eprintln!("{warning}");
        }
        Ok(output)
    }

    // Command-level projection keeps a failed partial tick reviewable before
    // the common renderer applies its exit status.
    pub(super) fn output(&self, outcome: &SweepOutcome) -> crate::command::CommandOutput {
        let document = outcome_json(outcome, self.dry_run);
        let mut lines = self.human_lines(outcome);
        lines.extend(outcome.timing.as_ref().map(ToString::to_string));
        let exit_code =
            i32::from(outcome.no_workspace_loaded.is_some() || outcome.deadline_exceeded);
        Payload::blocks(document, vec![Block::text(lines.join("\n"))])
            .with_exit_code(exit_code)
            .into()
    }

    fn human_lines(&self, outcome: &SweepOutcome) -> Vec<String> {
        if outcome.lock_busy {
            return vec![
                "clock tick: another pass holds the lock on this host; exiting".to_string(),
            ];
        }
        if outcome.reports.is_empty()
            && outcome.auto_task_reports.is_empty()
            && outcome.external_merge_settlements.is_empty()
            && outcome.load_errors.is_empty()
            && !outcome.deadline_exceeded
        {
            return vec![format!(
                "clock tick[{}]: no schedules configured",
                outcome.machine_name
            )];
        }

        let show_all = self.verbose || self.dry_run;
        let mut lines = if outcome.deadline_exceeded {
            vec![format!(
                "clock tick: deadline exceeded; deferred workspaces: {}",
                outcome.skipped_workspaces.join(", ")
            )]
        } else {
            Vec::new()
        };
        for report in &outcome.reports {
            if show_all || report_is_noteworthy(report.action) {
                lines.push(format_routine_report_line(report));
            }
        }
        for report in &outcome.auto_task_reports {
            if show_all || report_is_noteworthy(report.action) {
                lines.push(format_auto_task_report_line(report));
            }
        }
        for settlement in &outcome.external_merge_settlements {
            lines.push(format_external_merge_settlement_line(settlement));
        }
        if lines.is_empty() && outcome.load_errors.is_empty() {
            // Retired rows are definitions the tick skips, not schedules.
            let evaluated = outcome
                .reports
                .iter()
                .filter(|report| report.action != "retired")
                .count();
            lines.push(format!(
                "clock tick[{}]: {} routine(s), {} auto-task(s), nothing due",
                outcome.machine_name,
                evaluated,
                outcome.auto_task_reports.len()
            ));
        }
        lines
    }
}

fn report_is_noteworthy(action: &str) -> bool {
    matches!(
        action,
        "fired" | "retry_fired" | "baselined" | "error" | "minted"
    )
}

fn format_routine_report_line(report: &RoutineSweepReport) -> String {
    let mut line = format!("{} ({}): {}", report.routine, report.source, report.action);
    append_report_details(&mut line, &report.reason, &report.slot);
    if let Some(run_id) = &report.run_id {
        line.push_str(&format!(" — run {run_id}"));
    }
    if !report.batch.is_empty() {
        line.push_str(&format!(" — batch [{}]", format_batch(&report.batch)));
    }
    line
}

/// `key (reason)` per batch member, in admission order.
pub(crate) fn format_batch(batch: &[BatchMember]) -> String {
    batch
        .iter()
        .map(|member| format!("{} ({})", member.key, member.reason))
        .collect::<Vec<_>>()
        .join(", ")
}

fn format_external_merge_settlement_line(report: &ExternalMergeSweepReport) -> String {
    format!(
        "{} ({}): settled — PR #{}",
        report.task_id, report.source, report.pr_number
    )
}

fn format_auto_task_report_line(report: &AutoTaskSweepReport) -> String {
    let mut line = format!(
        "{} ({}, auto-task): {}",
        report.name, report.source, report.action
    );
    append_report_details(&mut line, &report.reason, &report.slot);
    if let Some(task_id) = &report.task_id {
        line.push_str(&format!(" — task {task_id}"));
    }
    line
}

fn append_report_details(line: &mut String, reason: &Option<String>, slot: &Option<String>) {
    if let Some(reason) = reason {
        line.push_str(&format!(" — {reason}"));
    }
    if let Some(slot) = slot {
        line.push_str(&format!(" — slot {slot}"));
    }
}

fn run_sweep_for_selected_root(
    root_override: Option<&Path>,
    workspace_selector: Option<&str>,
    options: SweepOptions,
    env: &Env,
    timer: &mut PassTimer,
) -> Result<SweepOutcome, OrbitError> {
    let has_env_override = env
        .orbit_root()
        .and_then(OsStr::to_str)
        .is_some_and(|root| !root.trim().is_empty());
    if root_override.is_none() && !has_env_override {
        return run_sweep(env, options, workspace_selector, timer);
    }

    let cwd = std::env::current_dir().map_err(|error| OrbitError::Io(error.to_string()))?;
    let roots = RegisteredRuntimeFactory::resolve_roots_for_cwd(env, &cwd, root_override)?;
    run_sweep_at(env, &roots.global_root, options, workspace_selector, timer)
}

fn outcome_json(outcome: &SweepOutcome, dry_run: bool) -> serde_json::Value {
    let mut reports = outcome
        .reports
        .iter()
        .map(|report| {
            json!({
                "kind": "routine",
                "name": report.routine,
                "routine": report.routine,
                "source": report.source,
                "origin": report.origin,
                "action": report.action,
                "reason": report.reason,
                "slot": report.slot,
                "run_id": report.run_id,
                "task_id": null,
                "batch": report.batch,
                "elapsed_ms": report.elapsed_ms,
            })
        })
        .collect::<Vec<_>>();
    reports.extend(outcome.auto_task_reports.iter().map(|report| {
        json!({
            "kind": "auto_task",
            "name": report.name,
            "source": report.source,
            "origin": null,
            "action": report.action,
            "reason": report.reason,
            "slot": report.slot,
            "run_id": null,
            "task_id": report.task_id,
        })
    }));

    json!({
        "machine_name": outcome.machine_name,
        "machine_id": outcome.machine_id,
        "dry_run": dry_run,
        "lock_busy": outcome.lock_busy,
        "deadline_exceeded": outcome.deadline_exceeded,
        "skipped_workspaces": outcome.skipped_workspaces,
        "fired": outcome.reports.iter().filter(|report| {
            report.action == "fired" || report.action == "retry_fired"
        }).count(),
        "minted": outcome.auto_task_reports.iter().filter(|report| report.action == "minted").count(),
        "reports": reports,
        "load_errors": outcome.load_errors.iter().map(|error| json!({
            "source_workspace": error.source_workspace,
            "path": error.path.as_ref().map(|path| path.display().to_string()),
            "message": error.message,
        })).collect::<Vec<_>>(),
        "no_workspace_loaded": outcome.no_workspace_loaded,
        "clock_env_loaded": outcome.clock_env_loaded,
        "settled": outcome.external_merge_settlements.iter().map(|settlement| json!({
            "task_id": settlement.task_id,
            "source": settlement.source,
            "pr_number": settlement.pr_number,
        })).collect::<Vec<_>>(),
        "external_merge_settlements": outcome.external_merge_settlements.iter().map(|settlement| json!({
            "task_id": settlement.task_id,
            "source": settlement.source,
            "pr_number": settlement.pr_number,
        })).collect::<Vec<_>>(),
        "timing": outcome.timing,
    })
}
