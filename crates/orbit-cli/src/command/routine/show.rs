use clap::Args;
use orbit_cmd::registry_routines::routine_statuses;
use orbit_common::OrbitError;
use orbit_core::app::routine::{
    FireField, OwnerOnlyRoutine, RetiredRoutine, RoutineField, RoutineStatusReport,
    merge_recent_fires, project_fire, recent_fires, routine_breaker_events,
};
use orbit_types::workflow::automation::members::BatchMember;
use serde_json::{Map, Value, json};
use std::path::Path;

use crate::command::clock::tick;
use crate::command::{Block, CommandOut, Payload};
use crate::output::common::timestamp::short_utc_str;

const RECENT_FIRE_LIMIT: usize = 10;

const BREAKER_EVENT_LIMIT: usize = 10;

const ROUTINE_COLUMNS: &[(&str, RoutineField)] = &[
    ("name", RoutineField::Name),
    ("description", RoutineField::Description),
    ("source", RoutineField::Source),
    ("origin", RoutineField::Origin),
    ("path", RoutineField::Path),
    ("enabled", RoutineField::Enabled),
    ("paused_at", RoutineField::PausedAt),
    ("effective", RoutineField::Effective),
    ("cron", RoutineField::Cron),
    ("trigger", RoutineField::Trigger),
    ("automation", RoutineField::Automation),
    ("missed_run", RoutineField::MissedRun),
    ("target", RoutineField::Target),
    ("policy", RoutineField::Policy),
    ("next_due", RoutineField::NextDue),
    ("state", RoutineField::State),
    ("breaker", RoutineField::Breaker),
];

const FIRE_COLUMNS: &[(&str, FireField)] = &[
    ("slot", FireField::Slot),
    ("attempt", FireField::Attempt),
    ("state", FireField::State),
    ("run_id", FireField::RunId),
    ("detail", FireField::Detail),
    ("updated_at", FireField::UpdatedAt),
];

#[derive(Args)]
pub struct RoutineShowArgs {
    /// Routine name.
    pub name: String,
}

impl RoutineShowArgs {
    pub fn execute_without_runtime(
        self,
        env: &orbit_common::Env,
        global_root: &Path,
    ) -> CommandOut {
        let report = routine_statuses(env, global_root)?;
        let Some(status) = report
            .statuses
            .iter()
            .find(|status| status.routine.definition.name == self.name)
        else {
            // `routine list` hides a routine whose plugin is off; it still
            // resolves here, reported as inactive with the reason.
            if let Some(routine) = report
                .inactive_plugin_routines()
                .find(|routine| routine.name == self.name)
            {
                return Ok(inactive_detail(&report, routine).into());
            }
            // A replica lists what its owner schedules; it resolves here with
            // the owner-authority reason.
            if let Some(owned) = report
                .owner_only
                .iter()
                .find(|owned| owned.routine.definition.name == self.name)
            {
                return Ok(owner_only_detail(&report, owned).into());
            }
            return Err(OrbitError::InvalidInput(format!(
                "no routine named '{}' (see `orbit routine list`)",
                self.name
            )));
        };
        let scheduler = orbit_core::app::routine::RoutineStore {
            env,
            opener: orbit_core::app::workspace::store_opener(),
            global_root,
        };
        let cron_fires = recent_fires(scheduler, &self.name, RECENT_FIRE_LIMIT)?;
        let fires = merge_recent_fires(cron_fires, &status.recent_fires, RECENT_FIRE_LIMIT);
        let breaker_events = routine_breaker_events(scheduler, &self.name, BREAKER_EVENT_LIMIT)?;
        let definition = &status.routine.definition;

        let mut doc = Map::new();
        doc.insert("machine_name".into(), json!(report.machine_name));
        doc.insert("machine_id".into(), json!(report.machine_id));
        doc.extend(status.project(ROUTINE_COLUMNS));
        // Combine cron fire attempts (retries included) with automation-admitted
        // runs from `status.recent_fires`.
        doc.insert(
            "recent_fires".into(),
            json!(
                fires
                    .iter()
                    .map(|fire| project_fire(fire, FIRE_COLUMNS))
                    .collect::<Vec<_>>()
            ),
        );
        doc.insert("breaker_events".into(), json!(breaker_events));
        let doc = Value::Object(doc);

        use std::fmt::Write as _;
        let mut out = String::new();
        let _ = writeln!(out, "Name: {}", definition.name);
        if !definition.description.is_empty() {
            let _ = writeln!(out, "Description: {}", definition.description);
        }
        let _ = writeln!(
            out,
            "Source: {} ({}, {} origin)",
            status.routine.source_workspace,
            status.routine.path.display(),
            status.routine.origin.as_str()
        );
        let _ = writeln!(out, "Target: {}", definition.target.as_ref_string());
        if let Some(diagnostic) = &status.automation {
            let _ = writeln!(
                out,
                "Automation: {}",
                serde_json::to_string_pretty(diagnostic)
                    .map_err(|e| OrbitError::InvalidInput(e.to_string()))?
            );
        }

        if let Some(trigger) = &definition.trigger.state {
            let _ = writeln!(
                out,
                "State trigger: {}",
                serde_json::to_string(trigger)
                    .map_err(|e| OrbitError::InvalidInput(e.to_string()))?
            );
            let batch = status
                .automation
                .as_ref()
                .and_then(|diagnostic| diagnostic.get("batch"))
                .map(|batch| serde_json::from_value::<Vec<BatchMember>>(batch.clone()))
                .transpose()
                .map_err(|e| OrbitError::InvalidInput(e.to_string()))?
                .unwrap_or_default();
            if !batch.is_empty() {
                let _ = writeln!(
                    out,
                    "Batch ({} of up to {}): {}",
                    batch.len(),
                    trigger.effective_batch_size(),
                    tick::format_batch(&batch)
                );
            }
        } else if let Some(condition) = &definition.trigger.condition {
            let _ = writeln!(
                out,
                "Trigger: {} condition \"{}\" (fires once per subject edge; see `orbit automation \
                 explain {}`)",
                condition.scope.as_str(),
                condition.when,
                definition.name
            );
        } else {
            let _ = writeln!(
                out,
                "Trigger: cron \"{}\" (missed_run: {})",
                definition.trigger.cron,
                match definition.trigger.missed_run {
                    orbit_types::workflow::MissedRunPolicy::CatchUpOnce => "catch_up_once",
                    orbit_types::workflow::MissedRunPolicy::Skip => "skip",
                }
            );
        }
        if let Some(when) = &definition.trigger.when {
            let _ = writeln!(
                out,
                "Guard: when \"{when}\" (guard_miss: {})",
                definition.trigger.guard_miss.unwrap_or_default().as_str()
            );
        }
        let _ = writeln!(
            out,
            "Policy: timeout {}m, retries max {} (backoff {}m), overlap {}",
            definition.policy.timeout_minutes,
            definition.policy.retries.max,
            definition.policy.retries.backoff_minutes,
            match definition.policy.overlap {
                orbit_types::workflow::OverlapPolicy::Forbid => "forbid",
                orbit_types::workflow::OverlapPolicy::Allow => "allow",
            }
        );
        let _ = writeln!(
            out,
            "Enabled: {} | Paused: {}",
            definition.enabled,
            status
                .paused_at
                .as_deref()
                .map(|at| format!("yes (since {})", short_utc_str(at)))
                .unwrap_or_else(|| "no".to_string())
        );
        let _ = writeln!(
            out,
            "Effective on this host: {}",
            if status.effective() { "yes" } else { "no" }
        );
        if status.tripped().is_some() {
            let _ = writeln!(out, "Next due: tripped (fires only as a breaker trial)");
        } else {
            let _ = writeln!(
                out,
                "Next due: {}",
                status
                    .next_due
                    .as_deref()
                    .map_or_else(|| "unknown".to_string(), short_utc_str)
            );
        }
        if let Some(notice) = super::list::tripped_notice(status) {
            let _ = writeln!(out, "Circuit breaker: {notice}");
            let _ = writeln!(
                out,
                "  fire once now: orbit routine breaker bypass {}",
                definition.name
            );
        }
        if !breaker_events.is_empty() {
            let _ = writeln!(out, "Breaker events:");
            for event in &breaker_events {
                let detail = event
                    .detail
                    .as_deref()
                    .map(|detail| format!(" ({detail})"))
                    .unwrap_or_default();
                let run = event
                    .run_id
                    .as_deref()
                    .map(|run_id| format!(" run {run_id}"))
                    .unwrap_or_default();
                let _ = writeln!(
                    out,
                    "  [{}] {} by {}{}{}",
                    event.event,
                    short_utc_str(&event.at),
                    event.actor,
                    detail,
                    run
                );
            }
        }
        if fires.is_empty() {
            let _ = writeln!(out, "Recent fires: none");
        } else {
            let _ = writeln!(out, "Recent fires:");
            for fire in &fires {
                let run = fire
                    .run_id
                    .as_deref()
                    .map(|run_id| format!(" run {run_id}"))
                    .unwrap_or_default();
                let detail = fire
                    .detail
                    .as_deref()
                    .map(|detail| format!(" — {detail}"))
                    .unwrap_or_default();
                let _ = writeln!(
                    out,
                    "  [{}] slot {} attempt {}{}{}",
                    fire.state.as_str(),
                    short_utc_str(&fire.slot),
                    fire.attempt,
                    run,
                    detail
                );
            }
        }
        Ok(Payload::blocks(doc, vec![Block::prose(out)]).into())
    }
}

/// A routine seeded by a plugin that is off where it lives: no schedule state,
/// only where it is and why it never fires.
fn inactive_detail(report: &RoutineStatusReport, routine: &RetiredRoutine) -> Payload {
    let doc = json!({
        "machine_name": report.machine_name,
        "machine_id": report.machine_id,
        "name": routine.name,
        "source": routine.source_workspace,
        "origin": routine.origin.as_str(),
        "path": routine.path.display().to_string(),
        "target": format!("job:{}", routine.job),
        "effective": false,
        "plugin_inactive": true,
        "skipped_reason": routine.reason,
    });
    let out = format!(
        "Name: {}\nSource: {} ({}, {} origin)\nTarget: job:{}\nEffective on this host: no\n\
         Inactive: {}\n",
        routine.name,
        routine.source_workspace,
        routine.path.display(),
        routine.origin.as_str(),
        routine.job,
        routine.reason
    );
    Payload::blocks(doc, vec![Block::prose(out)])
}

fn owner_only_detail(report: &RoutineStatusReport, owned: &OwnerOnlyRoutine) -> Payload {
    let routine = &owned.routine;
    let target = routine.definition.target.as_ref_string();
    let doc = json!({
        "machine_name": report.machine_name,
        "machine_id": report.machine_id,
        "name": routine.definition.name,
        "source": routine.source_workspace,
        "origin": routine.origin.as_str(),
        "path": routine.path.display().to_string(),
        "target": target,
        "enabled": routine.definition.enabled,
        "effective": false,
        "owner_only": true,
        "owner_machine": owned.owner_machine,
        "skipped_reason": owned.reason,
    });
    let out = format!(
        "Name: {}\nSource: {} ({}, {} origin)\nTarget: {}\nEffective on this host: no\n\
         Owner-only: {}\n",
        routine.definition.name,
        routine.source_workspace,
        routine.path.display(),
        routine.origin.as_str(),
        target,
        owned.reason
    );
    Payload::blocks(doc, vec![Block::prose(out)])
}
