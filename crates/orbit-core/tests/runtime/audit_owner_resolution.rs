//! An unresolved mutating call shows the commits it recorded, and its
//! owner settles it once: one final row, marked as the owner's finding and
//! not an outcome Orbit observed, with nothing run again.

use orbit_core::runtime::Run;
use orbit_store::contract::{AuditOwnerResolved, AuditStepOutcome};
use orbit_types::telemetry::{AuditEventStatus, AuditOwnerFinding, AuditOwnerResolution};
use std::path::Path;

use super::audit_commit_report::{
    FAILED_AUDIT_TITLE, add_unless_the_call_reports_failure, clear_audit_failure,
    install_audit_failure, mark_reservations_ended, reservation_ids, rows_for_execution,
    tasks_titled, test_runtime,
};

/// The audit row of a committed `orbit.task.add` fails, so its reservation
/// holds the call. Its steps name the commits it made; the owner's finding
/// settles it with exactly one final row, and a replay changes nothing.
fn the_owner_settles_an_unresolved_call_with_one_final_row() {
    let (_root, runtime, repo_root, database) = test_runtime();
    install_audit_failure(&database);
    let committed = add_unless_the_call_reports_failure(&runtime, &repo_root, FAILED_AUDIT_TITLE);
    assert_eq!(committed["audit_warning"]["code"], "audit_row_unpersisted");
    let reserved = reservation_ids(&database);
    assert_eq!(
        reserved.len(),
        1,
        "the call whose row failed keeps its reservation"
    );
    let execution_id = reserved[0].clone();

    let held = runtime
        .stored()
        .held_audit_reservations()
        .expect("held audit reservations");
    assert_eq!(held.len(), 1);
    assert!(
        held[0].reservation.records_steps,
        "a new call records steps"
    );
    let steps = &held[0].steps;
    // Each store numbers the steps it keeps in commit order.
    let (registry, host): (Vec<_>, Vec<_>) = steps
        .iter()
        .partition(|step| step.kind == "registry_commit");
    for kept in [&host, &registry] {
        assert_eq!(
            kept.iter().map(|step| step.step).collect::<Vec<_>>(),
            (1..=i64::try_from(kept.len()).expect("step count")).collect::<Vec<_>>(),
            "steps are numbered in commit order: {steps:?}"
        );
    }
    // Host-store and registry commits are recorded in their own
    // transactions; the task bundle write is recorded before it changes a
    // file and settled by its receipt.
    assert!(
        steps.iter().all(|step| match step.kind.as_str() {
            "store_commit" | "registry_commit" => step.outcome == AuditStepOutcome::Committed,
            "task_bundle" => {
                step.outcome == AuditStepOutcome::Committed
                    && step.target.is_some()
                    && step.generation.is_some()
            }
            _ => false,
        }),
        "{steps:?}"
    );
    assert!(
        steps.iter().any(|step| step.kind == "task_bundle"),
        "the task's bundle write is one of the call's steps: {steps:?}"
    );
    assert!(
        registry
            .iter()
            .any(|step| step.code_path.contains("task_index/binding.rs")),
        "the task's registration, its creation commit, is one of the call's steps: {steps:?}"
    );
    let recorded = step_count(&database, &execution_id);
    assert_eq!(recorded, host.len());

    let made = AuditOwnerResolution {
        finding: AuditOwnerFinding::Made,
        note: "the task bundle holds the committed task".to_string(),
    };
    let message = resolve(&runtime, &execution_id, &made)
        .expect_err("a call whose process may still run it is refused")
        .to_string();
    assert!(message.contains("still pending"), "{message}");
    assert!(rows_for_execution(&runtime, &execution_id).is_empty());

    mark_reservations_ended(&database);
    // While the audit store still refuses the row, the resolution writes
    // nothing and the call stays held.
    resolve(&runtime, &execution_id, &made).expect_err("the refused row fails the resolution");
    assert_eq!(reservation_ids(&database), reserved);
    assert!(rows_for_execution(&runtime, &execution_id).is_empty());

    clear_audit_failure(&database);
    assert_eq!(
        resolve(&runtime, &execution_id, &made).expect("the owner settles the call"),
        AuditOwnerResolved::Resolved
    );
    let rows = rows_for_execution(&runtime, &execution_id);
    assert_eq!(rows.len(), 1, "exactly one final row: {rows:?}");
    assert_eq!(rows[0].status, AuditEventStatus::Success);
    assert_eq!(rows[0].owner_resolution.as_ref(), Some(&made));
    assert!(
        reservation_ids(&database).is_empty(),
        "the reservation is gone"
    );
    assert_eq!(
        step_count(&database, &execution_id),
        recorded,
        "the steps stay with the final row"
    );

    assert_eq!(
        resolve(&runtime, &execution_id, &made).expect("a replay is accepted once"),
        AuditOwnerResolved::AlreadyResolved
    );
    let not_made = AuditOwnerResolution {
        finding: AuditOwnerFinding::NotMade,
        ..made
    };
    resolve(&runtime, &execution_id, &not_made).expect_err("a conflicting finding is refused");
    assert_eq!(rows_for_execution(&runtime, &execution_id).len(), 1);
    assert_eq!(
        tasks_titled(&runtime, FAILED_AUDIT_TITLE).len(),
        1,
        "nothing runs the call again"
    );
}

fn resolve(
    runtime: &Run,
    execution_id: &str,
    resolution: &AuditOwnerResolution,
) -> Result<AuditOwnerResolved, orbit_common::OrbitError> {
    runtime
        .stored()
        .resolve_audit_reservation_by_owner(execution_id, resolution)
}

fn step_count(database: &Path, execution_id: &str) -> usize {
    let connection = rusqlite::Connection::open(database).expect("open audit database");
    connection
        .query_row(
            "SELECT COUNT(*) FROM audit_steps WHERE execution_id = ?1",
            [execution_id],
            |row| row.get::<_, i64>(0),
        )
        .expect("count steps")
        .try_into()
        .expect("step count")
}

crate::scenario_table!(
    mutable_scenarios,
    the_owner_settles_an_unresolved_call_with_one_final_row,
);
