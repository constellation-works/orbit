//! A live resident cycle whose grant holds `recover` reads its workspace's
//! claim inspection (`orbit.drain.claims`) and reaches `orbit.task.recover`
//! action `recover_claim` through its broker, keyed on its action ledger.
//! A cycle without the right, a finished cycle, a non-brokered run and a
//! plain agent stay refused. Whether a claim is abandoned enough for a
//! resident is decided by core and covered in the distributed drain tests.

use orbit_core::app::resident;
use orbit_core::app::task;

use super::*;

fn claims(fx: &Fixture, workspace: &str) -> Result<Value, String> {
    fx.agent_call("orbit.drain.claims", json!({"workspace": workspace}))
}

#[cfg(unix)]
fn recover_claim(fx: &Fixture, workspace: &str, status: &str) -> Result<Value, String> {
    fx.agent_call(
        "orbit.task.recover_claim",
        json!({
            "claim_id": "claim-not-current",
            "expected_phase": "running",
            "status": status,
            "reason": "the claiming host stopped hours ago",
            "request_key": "resident-recover-1",
            "workspace": workspace,
            "model": "codex",
        }),
    )
}

#[cfg(unix)]
fn recover_claim_rows(fx: &Fixture, mandate: &str) -> Vec<ResidentActionRow> {
    task::get_task_history(fx.runtime.stored(), mandate)
        .unwrap()
        .iter()
        .filter(|entry| entry.event == RESIDENT_ACTION_EVENT)
        .filter_map(|entry| serde_json::from_str::<ResidentActionRow>(entry.note.as_deref()?).ok())
        .filter(|row| row.tool == "orbit.task.recover_claim")
        .collect()
}

#[test]
fn a_cycle_with_recover_reads_the_claim_inspection_and_no_other_caller_does() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::claim_recovery::a_cycle_with_recover_reads_the_claim_inspection_and_no_other_caller_does",
    ) {
        return;
    }
    let fx = fixture();
    let workspace = fx.runtime.base().workspace_id().unwrap();
    let watched = fx.task("Watched");

    let recoverer = fx.mandate(&watched);
    fx.grant(&recoverer, &["recover"]);
    let run = fx.cycle_run(&recoverer, "resident-claims-recover");
    fx.begin_cycle(&run, Utc::now());
    fx.as_cycle_agent(&run, || {
        let listed = claims(&fx, &workspace).expect("a cycle with `recover` lists claims");
        assert!(listed.is_array(), "{listed}");
        let error = claims(&fx, "ws_not_granted").expect_err("an uncovered workspace");
        assert!(error.contains("resident_scope_refused"), "{error}");
    });
    resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
    // A finished cycle is no resident: the operator row holds it.
    fx.as_cycle_agent(&run, || {
        let error = claims(&fx, &workspace).expect_err("a finished cycle");
        assert!(error.starts_with("capability denied:"), "{error}");
    });

    let dispatcher = fx.mandate(&watched);
    fx.grant(&dispatcher, &["dispatch"]);
    let run = fx.cycle_run(&dispatcher, "resident-claims-dispatch");
    fx.begin_cycle(&run, Utc::now());
    fx.as_cycle_agent(&run, || {
        let error = claims(&fx, &workspace).expect_err("a cycle without `recover`");
        assert!(error.contains("resident_right_refused"), "{error}");
    });

    let error = call(
        &fx.runtime,
        "orbit.drain.claims",
        json!({"workspace": workspace}),
        McpCapability::Agent,
    )
    .expect_err("a plain agent");
    assert!(error.starts_with("capability denied:"), "{error}");
}

#[cfg(unix)]
#[test]
fn a_brokered_cycle_with_recover_reaches_claim_recovery_on_its_ledger() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::claim_recovery::a_brokered_cycle_with_recover_reaches_claim_recovery_on_its_ledger",
    ) {
        return;
    }
    let fx = fixture();
    let workspace = fx.runtime.base().workspace_id().unwrap();
    let watched = fx.task("Watched");
    let mandate = fx.mandate(&watched);
    fx.grant(&mandate, &["recover"]);
    let run = fx.cycle_run(&mandate, "resident-recover-claim");
    fx.begin_cycle(&run, Utc::now());

    // Without its broker the cycle's run holds no operator authority.
    fx.as_cycle_agent(&run, || {
        let error = recover_claim(&fx, &workspace, "blocked").expect_err("no broker");
        assert!(error.starts_with("capability denied:"), "{error}");
    });
    assert!(recover_claim_rows(&fx, &mandate).is_empty());

    fx.as_brokered_cycle(&mandate, &run, || {
        let error = recover_claim(&fx, "ws_not_granted", "blocked").expect_err("foreign");
        assert!(error.contains("resident_scope_refused"), "{error}");

        // Admitted under `recover` and keyed on the ledger; the owner then
        // decides the claim itself, which here is not current.
        let error = recover_claim(&fx, &workspace, "blocked").expect_err("no such claim");
        assert!(error.contains("stale_claim"), "{error}");
        // A resident moves a recovered claim's task only to blocked or backlog.
        let error = recover_claim(&fx, &workspace, "archived").expect_err("archived");
        assert!(error.contains("resident_claim_recovery_refused"), "{error}");
    });
    let rows = recover_claim_rows(&fx, &mandate);
    assert!(!rows.is_empty(), "the recovery attempt is on the ledger");
    let cycle = format!("rcy-{run}");
    assert!(
        rows.iter().all(|row| row.cycle == cycle
            && row.key.starts_with(&format!("resident:{mandate}:{cycle}:"))),
        "each row names the mandate and cycle: {rows:?}"
    );

    let error = call(
        &fx.runtime,
        "orbit.task.recover_claim",
        json!({"claim_id": "claim-not-current", "workspace": workspace}),
        McpCapability::Agent,
    )
    .expect_err("a plain agent");
    assert!(error.starts_with("capability denied:"), "{error}");
}

/// An execution claim this host made whose reservation lapsed an hour ago and
/// that never bound a run: the abandoned attempt a resident may recover.
#[cfg(unix)]
fn record_abandoned_claim(fx: &Fixture, task_id: &str, claim_id: &str) {
    // The task records the claim as its current pull, as the admission path
    // does. It is written before the claim exists: history is refused while a
    // claim is active.
    fx.append_history(
        task_id,
        "pulled_by",
        json!({"claim_id": claim_id}).to_string(),
    );
    let claim = json!({
        "claim_id": claim_id,
        "task_id": task_id,
        "request_id": format!("req-{claim_id}"),
        "executed_on": {"machine_id": "fixture-machine", "machine_name": null},
        "run_context": {"run_id": "run-that-ended", "job_name": "test-job", "machine_name": null},
        "footprint": ["file:abandoned.txt"],
        "reservation_id": format!("res-{claim_id}"),
        "reservation_expires_at": (Utc::now() - chrono::Duration::hours(1)).to_rfc3339(),
        "phase": "claimed",
    });
    rusqlite::Connection::open(fx.runtime.base().global_root().join("orbit.db"))
        .unwrap()
        .execute(
            "INSERT INTO task_coordination_rows(workspace_id, kind, row_id, payload_json, journal_id, created_at)
             VALUES (?1, 'distributed-execution-claim-v1', ?2, ?3, 'fixture', ?4)",
            rusqlite::params![
                fx.runtime.base().workspace_id().unwrap(),
                claim_id,
                claim.to_string(),
                Utc::now().to_rfc3339(),
            ],
        )
        .unwrap();
}

#[cfg(unix)]
fn recover_abandoned(
    fx: &Fixture,
    workspace: &str,
    claim_id: &str,
    reason: &str,
) -> Result<Value, String> {
    fx.agent_call(
        "orbit.task.recover_claim",
        json!({
            "claim_id": claim_id,
            "expected_phase": "claimed",
            "status": "blocked",
            "reason": reason,
            "request_key": "resident-recover-once",
            "workspace": workspace,
            "model": "codex",
        }),
    )
}

/// A resident's real recovery of an abandoned claim, then the identical retry
/// from the same cycle. The retry replays the recorded receipt rather than
/// recovering again, and the same key with a different reason stays refused.
#[cfg(unix)]
#[test]
fn a_real_recovery_repeated_in_its_cycle_replays_its_receipt() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::claim_recovery::a_real_recovery_repeated_in_its_cycle_replays_its_receipt",
    ) {
        return;
    }
    let fx = fixture();
    let workspace = fx.runtime.base().workspace_id().unwrap();
    let watched = fx.task("Watched");
    let abandoned = fx.task("Abandoned");
    // A claimed attempt belongs to a task the owner has in progress.
    task::update_task_as_human(
        &fx.runtime,
        &abandoned,
        TaskUpdateParams {
            plan: Some("Run the attempt until it is abandoned.".into()),
            status: Some(orbit_types::task::TaskStatus::InProgress),
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .unwrap();
    record_abandoned_claim(&fx, &abandoned, "resident-abandoned-claim");
    let mandate = fx.mandate(&watched);
    fx.grant(&mandate, &["recover"]);
    let run = fx.cycle_run(&mandate, "resident-recover-replay");
    fx.begin_cycle(&run, Utc::now());
    let reason = "the claiming host stopped hours ago";

    fx.as_brokered_cycle(&mandate, &run, || {
        let recovered = recover_abandoned(&fx, &workspace, "resident-abandoned-claim", reason)
            .expect("an abandoned claim is recovered");
        assert_eq!(recovered["phase"], "revoked", "{recovered}");

        let replayed = recover_abandoned(&fx, &workspace, "resident-abandoned-claim", reason)
            .expect("an identical retry replays its receipt");
        assert_eq!(replayed["claim_id"], recovered["claim_id"], "{replayed}");
        assert_eq!(replayed["phase"], "revoked", "{replayed}");

        let error = recover_abandoned(
            &fx,
            &workspace,
            "resident-abandoned-claim",
            "another reason",
        )
        .expect_err("a different reason under the same request key");
        assert!(error.contains("mutation_mismatch"), "{error}");
    });
    assert_eq!(
        task::get_task(fx.runtime.stored(), &abandoned)
            .unwrap()
            .status,
        orbit_types::task::TaskStatus::Blocked
    );

    // The recovery reason names the mandate and cycle on the task itself.
    let scope = format!("resident:{mandate}:rcy-{run}");
    let named = task::get_task_history(fx.runtime.stored(), &abandoned)
        .unwrap()
        .iter()
        .any(|entry| {
            entry
                .note
                .as_deref()
                .is_some_and(|note| note.contains(&scope))
        });
    assert!(named, "the task history names {scope}");

    // The recovery and its replay hold distinct keys on the mandate's ledger,
    // all under this cycle.
    let cycle = format!("rcy-{run}");
    let rows = recover_claim_rows(&fx, &mandate);
    let keys: std::collections::BTreeSet<&str> = rows.iter().map(|row| row.key.as_str()).collect();
    assert!(keys.len() >= 2, "{rows:?}");
    assert!(rows.iter().all(|row| row.cycle == cycle), "{rows:?}");
}
