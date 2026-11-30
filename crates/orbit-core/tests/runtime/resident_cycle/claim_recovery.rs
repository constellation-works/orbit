//! A live resident cycle whose grant holds `recover` reads its workspace's
//! claim inspection (`orbit.drain.claims`) and reaches `orbit.task.recover`
//! action `recover_claim` through its broker, keyed on its action ledger.
//! A cycle without the right, a finished cycle, a non-brokered run and a
//! plain agent stay refused. Whether a claim is abandoned enough for a
//! resident is decided by core and covered in the distributed drain tests.

use orbit_core::app::resident;

use super::*;

fn claims(fx: &Fixture, workspace: &str) -> Result<Value, String> {
    fx.agent_call("orbit.drain.claims", json!({"workspace": workspace}))
}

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

fn recover_claim_rows(fx: &Fixture, mandate: &str) -> Vec<ResidentActionRow> {
    fx.runtime
        .get_task_history(mandate)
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
    let workspace = fx.runtime.workspace_id().unwrap();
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
    let workspace = fx.runtime.workspace_id().unwrap();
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
