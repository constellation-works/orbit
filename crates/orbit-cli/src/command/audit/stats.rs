use clap::Args;
use orbit_core::Core;
use orbit_core::app::audit::{
    AuditReservationState, AuditStep, AuditStepOutcome, Command, HeldAuditCall,
    HeldAuditReservation, Outcome, PluginLoadRefusal, exec,
};
use orbit_types::plugin::escape_terminal_control;
use orbit_types::telemetry::AuditStats;
use serde_json::{Value, json};

use crate::command::{CommandOut, ExecuteCore, Payload};
use crate::output::common::timestamp::short_utc;
use crate::parse::parse_since;

#[derive(Args)]
pub struct AuditStatsArgs {
    /// Stats since duration or timestamp
    #[arg(long)]
    pub since: Option<String>,
    /// Filter by tool name; name a family action as `family:action`
    #[arg(long)]
    pub tool: Option<String>,
}

impl ExecuteCore for AuditStatsArgs {
    fn execute(self, core: &Core) -> CommandOut {
        let since = self.since.map(|s| parse_since(&s)).transpose()?;
        let Outcome::Stats {
            stats,
            policy_denials,
            reservations,
            held_calls,
            plugin_refusals,
        } = exec(
            core,
            Command::Stats {
                since,
                tool: self.tool,
            },
        )?
        else {
            unreachable!("audit stats returned an unrelated outcome");
        };

        let text = format!(
            "Total:             {}\nSuccess:           {}\nFailure:           {}\nDenied:            {}\nAvg duration (ms): {:.1}\nP95 duration (ms): {}\nMax duration (ms): {}\nCaller reports:    {} (not included above){}{}{}{}",
            stats.total,
            stats.success_count,
            stats.failure_count,
            stats.denied_count,
            stats.avg_duration_ms,
            stats.p95_duration_ms,
            stats.max_duration_ms,
            stats.caller_reports,
            denied_operations_section(&policy_denials.by_operation),
            reservations_section(&reservations),
            held_calls_section(&held_calls),
            plugin_refusals_section(&plugin_refusals),
        );
        let mut doc = stats_to_json(&stats, &policy_denials.by_operation);
        doc["reservations"] = reservations_to_json(&reservations);
        doc["held_calls"] = held_calls_to_json(&held_calls);
        doc["plugin_load_refusals"] = plugin_refusals_to_json(&plugin_refusals);
        Ok(Payload::detail(doc, text).into())
    }
}

/// The governed-operation denial breakdown, or an empty string when no
/// governed operation was refused in scope.
///
/// Uses the dashboard's canonical capability/policy decisions, including v2
/// policy events. `Denied:` above also counts coordination and protocol
/// refusals and refused plugin loads.
fn denied_operations_section(denied_by_operation: &[(String, i64)]) -> String {
    use std::fmt::Write as _;

    let mut section = String::new();
    if denied_by_operation.is_empty() {
        return section;
    }

    let _ = write!(section, "\nDenied governed operations:");
    for (operation, count) in denied_by_operation {
        let _ = write!(section, "\n  {count:>6}  {operation}");
    }
    section
}

/// Mutating calls whose audit record is still reserved, or an empty string
/// when none is. A pending call is still running; an unresolved one ended
/// without recording an outcome, so whether its change was made is not known.
fn reservations_section(reservations: &[HeldAuditReservation]) -> String {
    use std::fmt::Write as _;

    let mut section = String::new();
    if reservations.is_empty() {
        return section;
    }
    let count = |state| {
        reservations
            .iter()
            .filter(|held| held.state == state)
            .count()
    };
    let _ = write!(
        section,
        "\nReserved calls:    {} pending, {} unresolved",
        count(AuditReservationState::Pending),
        count(AuditReservationState::Unresolved),
    );
    for held in reservations
        .iter()
        .filter(|held| held.state == AuditReservationState::Unresolved)
    {
        let call = &held.reservation.reservation;
        let _ = write!(
            section,
            "\n  unresolved  {}  {}  {}{}{}{}",
            short_utc(held.reservation.created_at),
            call.tool_name,
            call.execution_id,
            call.target
                .as_deref()
                .map(|target| format!("  target {target}"))
                .unwrap_or_default(),
            call.destination_workspace_id
                .as_deref()
                .map(|workspace| format!("  in workspace {workspace}"))
                .unwrap_or_default(),
            call.task_id
                .as_deref()
                .map(|task| format!("  run's task {task}"))
                .unwrap_or_default(),
        );
        let _ = write!(section, "\n    {}", steps_line(held));
    }
    section
}

/// What an unresolved call's steps show about its commits.
fn steps_line(held: &HeldAuditReservation) -> String {
    if !held.reservation.records_steps {
        return "steps not captured: reserved before Orbit recorded them".to_string();
    }
    if held.steps.is_empty() {
        return "no commit recorded".to_string();
    }
    steps_text(&held.steps)
}

/// The steps one call recorded, as the operator reads them.
fn steps_text(steps: &[AuditStep]) -> String {
    let listed = steps
        .iter()
        .map(|step| match (&step.target, step.generation) {
            (Some(task), Some(generation)) => format!(
                "{} (task {task} write {generation}: {})",
                step.code_path,
                step_outcome_label(step.outcome)
            ),
            (Some(target), None) => format!(
                "{} {target} ({})",
                step.kind,
                effect_outcome_label(step.outcome, step.receipt.as_deref())
            ),
            _ => step.code_path.clone(),
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!("{} step(s) recorded: {listed}", steps.len())
}

/// A step's outcome as the operator reads it: a prepared step has no
/// receipt, so whether it committed is not known.
fn step_outcome_label(outcome: AuditStepOutcome) -> &'static str {
    match outcome {
        AuditStepOutcome::Prepared => "unknown, no receipt",
        AuditStepOutcome::Committed => "committed",
        AuditStepOutcome::Aborted => "rolled back",
    }
}

/// An effect's outcome as the operator reads it, with its receipt.
fn effect_outcome_label(outcome: AuditStepOutcome, receipt: Option<&str>) -> String {
    let label = match outcome {
        AuditStepOutcome::Prepared => return "unknown, no receipt".to_string(),
        AuditStepOutcome::Committed => "made",
        AuditStepOutcome::Aborted => "not made",
    };
    match receipt {
        Some(receipt) => format!("{label}: {receipt}"),
        None => label.to_string(),
    }
}

/// Calls that completed while a step of theirs has no receipt, or an empty
/// string when none did. Their rows stay until the step settles or the
/// owner records what they found.
fn held_calls_section(held_calls: &[HeldAuditCall]) -> String {
    use std::fmt::Write as _;

    let mut section = String::new();
    if held_calls.is_empty() {
        return section;
    }
    let _ = write!(
        section,
        "\nCalls with an unknown step: {}",
        held_calls.len()
    );
    for held in held_calls {
        let event = &held.event;
        let _ = write!(
            section,
            "\n  {}  {}  {}  {}",
            short_utc(event.timestamp),
            event.tool_name.as_deref().unwrap_or(&event.command),
            event.execution_id,
            event.status,
        );
        let _ = write!(section, "\n    {}", steps_text(&held.steps));
    }
    section
}

/// Plugins this host refused to load, or an empty string when none was. A
/// refusal leaves one audit row however many processes met it; this is how
/// many did, and for how long.
fn plugin_refusals_section(refusals: &[PluginLoadRefusal]) -> String {
    use std::fmt::Write as _;

    let mut section = String::new();
    if refusals.is_empty() {
        return section;
    }
    let _ = write!(section, "\nRefused plugins:   {}", refusals.len());
    for refusal in refusals {
        let _ = write!(
            section,
            "\n  {}  {}  {} load(s) from {} to {}  {}\n    {}",
            escape_terminal_control(&refusal.reason.plugin_name),
            escape_terminal_control(&refusal.reason.check_name),
            refusal.refused_loads,
            short_utc(refusal.first_seen_at),
            short_utc(refusal.last_seen_at),
            if refusal.ended_at.is_some() {
                "ended"
            } else {
                "standing"
            },
            escape_terminal_control(&refusal.reason.message),
        );
    }
    section
}

fn plugin_refusals_to_json(refusals: &[PluginLoadRefusal]) -> Value {
    Value::Array(
        refusals
            .iter()
            .map(|refusal| {
                json!({
                    "plugin": refusal.reason.plugin_name,
                    "check": refusal.reason.check_name,
                    "message": refusal.reason.message,
                    "execution_id": refusal.execution_id,
                    "first_seen_at": refusal.first_seen_at,
                    "last_seen_at": refusal.last_seen_at,
                    "refused_loads": refusal.refused_loads,
                    "ended_at": refusal.ended_at,
                })
            })
            .collect(),
    )
}

fn steps_to_json(steps: &[AuditStep]) -> Value {
    Value::Array(
        steps
            .iter()
            .map(|step| {
                json!({
                    "step": step.step,
                    "kind": step.kind,
                    "code_path": step.code_path,
                    "recorded_at": step.recorded_at,
                    "target": step.target,
                    "generation": step.generation,
                    "outcome": step.outcome.as_str(),
                    "receipt": step.receipt,
                })
            })
            .collect(),
    )
}

fn held_calls_to_json(held_calls: &[HeldAuditCall]) -> Value {
    Value::Array(
        held_calls
            .iter()
            .map(|held| {
                json!({
                    "execution_id": held.event.execution_id,
                    "timestamp": held.event.timestamp,
                    "tool_name": held.event.tool_name,
                    "command": held.event.command,
                    "status": held.event.status,
                    "steps": steps_to_json(&held.steps),
                })
            })
            .collect(),
    )
}

fn reservations_to_json(reservations: &[HeldAuditReservation]) -> Value {
    Value::Array(
        reservations
            .iter()
            .map(|held| {
                let call = &held.reservation.reservation;
                json!({
                    "execution_id": call.execution_id,
                    "state": held.state,
                    "tool_name": call.tool_name,
                    "entry_point": call.entry_point,
                    "role": call.role,
                    "workspace_id": call.workspace_id,
                    "task_id": call.task_id,
                    "target": call.target,
                    "destination_workspace_id": call.destination_workspace_id,
                    "job_run_id": call.job_run_id,
                    "activity_id": call.activity_id,
                    "pid": call.pid,
                    "host": call.host,
                    "created_at": held.reservation.created_at,
                    "unresolved_at": held.reservation.unresolved_at,
                    "records_steps": held.reservation.records_steps,
                    "steps": steps_to_json(&held.steps),
                })
            })
            .collect(),
    )
}

fn stats_to_json(stats: &AuditStats, denied_by_operation: &[(String, i64)]) -> Value {
    json!({
        "total": stats.total,
        "success_count": stats.success_count,
        "failure_count": stats.failure_count,
        "denied_count": stats.denied_count,
        "caller_report_count": stats.caller_reports,
        "policy_denied_count": denied_by_operation.iter().map(|(_, count)| count).sum::<i64>(),
        "avg_duration_ms": stats.avg_duration_ms,
        "p95_duration_ms": stats.p95_duration_ms,
        "max_duration_ms": stats.max_duration_ms,
        "denied_by_operation": denied_by_operation
            .iter()
            .map(|(operation, count)| json!({ "operation": operation, "count": count }))
            .collect::<Vec<_>>(),
    })
}
