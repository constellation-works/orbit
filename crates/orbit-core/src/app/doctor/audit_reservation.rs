//! The `audit-reservations` row: mutating tool calls whose audit record is
//! still reserved. A call reserves its record before it runs and completes it
//! with its row after. A reservation still held is pending past a short age
//! (its process is alive: still running the call, or a long-lived server that
//! finished it without recording its row), or unresolved (its process ended
//! before recording its outcome). The row only reads; `orbit gc audit --confirm` marks.

use super::automation::format_age;
use super::command::{actionable_check, check};
use super::{WorkspaceDoctorResult, WorkspaceDoctorStatus};
use crate::runtime::Stored;
use crate::runtime::audit::reservation::AuditReservationState;

const CHECK: &str = "audit-reservations";

/// A pending reservation older than this is reported: a mutating call that
/// stays pending longer is rare.
const LONG_PENDING: chrono::Duration = chrono::Duration::minutes(15);

pub(super) fn doctor_check_audit_reservations(runtime: &Stored) -> WorkspaceDoctorResult {
    let now = chrono::Utc::now();
    let held = match runtime.held_audit_reservations() {
        Ok(held) => held,
        Err(error) => {
            return check(
                CHECK,
                WorkspaceDoctorStatus::Warning,
                format!("cannot inspect audit reservations: {error}"),
            );
        }
    };
    let threshold = format_age(LONG_PENDING);
    let long_pending = held
        .iter()
        .filter(|held| {
            held.state == AuditReservationState::Pending
                && now - held.reservation.created_at > LONG_PENDING
        })
        .count();
    let unresolved: Vec<_> = held
        .iter()
        .filter(|held| held.state == AuditReservationState::Unresolved)
        .collect();
    if long_pending == 0 && unresolved.is_empty() {
        return check(
            CHECK,
            WorkspaceDoctorStatus::Ok,
            format!(
                "no mutating tool call is unresolved or has held its audit reservation for over \
                 {threshold}"
            ),
        );
    }
    let calls = unresolved
        .iter()
        .map(|held| {
            let call = &held.reservation.reservation;
            let task = call
                .task_id
                .as_deref()
                .map(|task| format!(", run's task {task}"))
                .unwrap_or_default();
            let target = call
                .target
                .as_deref()
                .map(|target| format!(", target {target}"))
                .unwrap_or_default();
            let destination = call
                .destination_workspace_id
                .as_deref()
                .map(|workspace| format!(", in workspace {workspace}"))
                .unwrap_or_default();
            format!(
                "{} ({}{target}{destination}{task}, {} ago)",
                call.execution_id,
                call.tool_name,
                format_age(now - held.reservation.created_at)
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    let unresolved_detail = if calls.is_empty() {
        String::new()
    } else {
        format!(": {calls}")
    };
    actionable_check(
        CHECK,
        WorkspaceDoctorStatus::Warning,
        format!(
            "{long_pending} mutating tool call(s) still pending after {threshold}; {} \
             unresolved call(s) whose process ended without recording an outcome, so whether \
             each change was made is not known{unresolved_detail}",
            unresolved.len()
        ),
        "For each unresolved call, check whether its change was made (the tool and target \
         named here, and `orbit audit stats`); Orbit records no outcome for it and never runs \
         it again. A pending call's process is still alive: it may still be running the \
         call, or a long-lived server may have finished it without recording its row; it is \
         reported unresolved once that process ends."
            .to_string(),
    )
}
