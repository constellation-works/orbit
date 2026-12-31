use clap::Args;
use orbit_cmd::registry_routines::{routine_statuses, routine_statuses_for_workspace};
use orbit_core::app::routine::{FireField, RetiredRoutine, RoutineField, RoutineStatus};
use serde_json::json;
use std::path::Path;

use crate::command::{CommandOut, Payload};
use crate::output::common::render::detail_text;
use crate::output::common::table::{Cell, Column, Table};
use crate::output::common::timestamp::short_utc_str;

const ROUTINE_COLUMNS: &[(&str, RoutineField)] = &[
    ("name", RoutineField::Name),
    ("source", RoutineField::Source),
    ("origin", RoutineField::Origin),
    ("target", RoutineField::Target),
    ("enabled", RoutineField::Enabled),
    ("paused_at", RoutineField::PausedAt),
    ("effective", RoutineField::Effective),
    ("cron", RoutineField::Cron),
    ("next_due", RoutineField::NextDue),
    ("breaker", RoutineField::Breaker),
    (
        "last_fire",
        RoutineField::LastFire(&[
            ("slot", FireField::Slot),
            ("attempt", FireField::Attempt),
            ("state", FireField::State),
            ("run_id", FireField::RunId),
            ("detail", FireField::Detail),
        ]),
    ),
];

#[derive(Args)]
pub struct RoutineListArgs {
    /// Also list routines of switched-off plugins
    #[arg(long, visible_alias = "all")]
    pub include_inactive_plugins: bool,
}

impl RoutineListArgs {
    pub fn execute_without_runtime(
        self,
        env: &orbit_common::Env,
        global_root: &Path,
        workspace_selector: Option<&str>,
    ) -> CommandOut {
        let report = match workspace_selector {
            Some(selector) => routine_statuses_for_workspace(env, global_root, selector)?,
            None => routine_statuses(env, global_root)?,
        };
        // A routine a plugin seeded never fires while that plugin is off where
        // it lives, so it is hidden unless asked for.
        let retired: Vec<_> = report
            .listed_retired(self.include_inactive_plugins)
            .collect();

        let doc = json!({
            "machine_name": report.machine_name,
            "machine_id": report.machine_id,
            "routines": report
                .statuses
                .iter()
                .map(|status| status.project(ROUTINE_COLUMNS))
                .collect::<Vec<_>>(),
            "retired": report.retired_rows(self.include_inactive_plugins),
            "owner_only": report.owner_only_rows(),
            "load_errors": report.load_error_rows(),
        });

        // `orbit routine show <name>` prints a routine's full definition.
        // ORIGIN, NEXT DUE and LAST FIRE are optional under width pressure;
        // NAME, ENABLED and PAUSED stay whole.
        let mut table = Table::new(vec![
            Column::new("NAME").fixed(),
            Column::new("SOURCE"),
            Column::new("ORIGIN").fixed().optional(),
            Column::new("ENABLED").fixed(),
            Column::new("PAUSED").fixed(),
            Column::new("NEXT DUE").fixed().optional(),
            Column::new("LAST FIRE").fixed().optional(),
        ])
        .empty_message(match workspace_selector {
            Some(selector) => format!("no routines found in workspace '{selector}'"),
            None => format!(
                "no routines found (host {}); register an owner checkout that defines \
                 .orbit/routines/*.yaml",
                report.machine_name
            ),
        });
        for status in &report.statuses {
            let last_fire = status
                .last_fire
                .as_ref()
                .map(|fire| format!("{} @ {}", fire.state.as_str(), short_utc_str(&fire.slot)))
                .unwrap_or_else(|| "—".to_string());
            table.add_row(vec![
                Cell::new(&status.routine.definition.name),
                Cell::new(&status.routine.source_workspace),
                Cell::new(status.routine.origin.as_str()),
                Cell::new(if status.routine.definition.enabled {
                    "yes"
                } else {
                    "no"
                }),
                Cell::new(if status.paused_at.is_some() {
                    "yes"
                } else {
                    "no"
                }),
                // A tripped routine fires again only for a trial.
                Cell::new(if status.tripped().is_some() {
                    "tripped".to_string()
                } else {
                    status
                        .next_due
                        .as_deref()
                        .map_or_else(|| "—".to_string(), short_utc_str)
                }),
                Cell::new(last_fire),
            ]);
        }
        // A tripped routine names its error class and next trial.
        for status in &report.statuses {
            if let Some(notice) = tripped_notice(status) {
                table = table.trailing_notice(notice);
            }
        }
        // A condition routine also names its state and its last skip.
        for status in &report.statuses {
            let Some(condition) = status
                .automation
                .as_ref()
                .and_then(|automation| automation.get("condition"))
                .filter(|condition| !condition.is_null())
            else {
                continue;
            };
            table =
                table.trailing_notice(condition_notice(&status.routine.definition.name, condition));
        }
        // A definition targeting a retired job, or one whose plugin is off
        // (on request), is listed so the operator can see it exists, but it
        // has no schedule state of its own.
        let label = |routine: &RetiredRoutine| {
            if routine.skipped {
                "inactive"
            } else {
                "retired"
            }
        };
        for routine in &retired {
            table.add_row(vec![
                Cell::new(&routine.name),
                Cell::new(&routine.source_workspace),
                Cell::new(routine.origin.as_str()),
                Cell::new("—"),
                Cell::new("—"),
                Cell::new(label(routine)),
                Cell::new("—"),
            ]);
        }
        // A replica's other definitions are its owner's to schedule.
        for owned in &report.owner_only {
            table.add_row(vec![
                Cell::new(&owned.routine.definition.name),
                Cell::new(&owned.routine.source_workspace),
                Cell::new(owned.routine.origin.as_str()),
                Cell::new(if owned.routine.definition.enabled {
                    "yes"
                } else {
                    "no"
                }),
                Cell::new("—"),
                Cell::new("owner-only"),
                Cell::new("—"),
            ]);
        }
        // Context about where the list came from, not a record in it (spec §5).
        eprintln!("host: {}", report.machine_name);
        for owned in &report.owner_only {
            eprintln!(
                "{}",
                detail_text(&format!(
                    "owner-only [{}] ({}): {}",
                    owned.routine.source_workspace,
                    owned.routine.path.display(),
                    owned.reason
                ))
            );
        }
        for routine in &retired {
            eprintln!(
                "{}",
                detail_text(&format!(
                    "{} [{}] ({}): {}",
                    label(routine),
                    routine.source_workspace,
                    routine.path.display(),
                    routine.reason
                ))
            );
        }
        for error in &report.load_errors {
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
        // The rows the table lists, in its order. Load errors are not rows;
        // they are on stderr above.
        let records = ["routines", "retired", "owner_only"]
            .into_iter()
            .filter_map(|key| doc[key].as_array())
            .flatten()
            .cloned()
            .collect();
        Ok(Payload::detail_table(doc, table)
            .with_records(records)
            .into())
    }
}

/// One line for a routine whose circuit breaker is open: its error class,
/// next trial and the reset command. Shared with `routine show`.
pub(super) fn tripped_notice(status: &RoutineStatus) -> Option<String> {
    let breaker = status.tripped()?;
    let name = &status.routine.definition.name;
    let next_trial = status
        .next_trial_at()
        .map_or_else(|| "unknown".to_string(), |at| short_utc_str(&at));
    Some(format!(
        "tripped [{name}]: stopped after repeated {} failures; next trial {next_trial} \
         (orbit routine breaker reset {name})",
        breaker.error_class.as_deref().unwrap_or("failed"),
    ))
}

/// One line for a condition routine: its arm counts, any stall, and the last
/// skip with its reason.
fn condition_notice(name: &str, condition: &serde_json::Value) -> String {
    let count = |key: &str| condition[key].as_u64().unwrap_or(0);
    let mut line = format!(
        "condition [{name}]: {} armed, {} holding, {} waiting, {} fired",
        count("armed"),
        count("holding"),
        count("waiting"),
        count("fired"),
    );
    if let Some(stall) = condition.get("stall") {
        line.push_str(&format!(
            "; STALLED {} (orbit automation clear-stall {name})",
            stall["reason"].as_str().unwrap_or_default()
        ));
    }
    if let Some(skip) = condition.get("last_skip") {
        line.push_str(&format!(
            "; last skip {} @ {}",
            skip["reason"].as_str().unwrap_or_default(),
            skip["at"].as_str().map_or_else(String::new, short_utc_str)
        ));
    }
    if condition["ownership"]
        .as_str()
        .is_some_and(|ownership| ownership != "owned_here")
    {
        line.push_str(&format!(
            "; never fires here ({})",
            condition["ownership"].as_str().unwrap_or_default()
        ));
    }
    line
}
