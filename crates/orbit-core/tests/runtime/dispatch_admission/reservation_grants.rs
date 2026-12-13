//! A no-diff grant checks persistent holders while retaining no files.

use orbit_core::app::task;
use orbit_engine::HostEnvironment;
use orbit_store::contract::{
    AdmissionRunContext, ExecutionClaim, ExecutionClaimPhase, ExecutionLocation,
};

use super::*;

fn no_diff_grants_check_frozen_claims_after_reservation_expiry() {
    let (_root, runtime, repo) = runtime();
    std::fs::write(repo.join("shared.txt"), "fixture\n").unwrap();
    let holder = seed(&runtime, Seed::default());
    let review = seed(
        &runtime,
        Seed {
            tags: &["no-diff-expected"],
            context_files: Some(&["file:shared.txt"]),
            ..Seed::default()
        },
    );
    // A durable claim snapshot whose original reservation has expired. Its
    // task is backlog on a different context, isolating the frozen footprint
    // from both active task envelopes and persistent file reservation rows.
    let mut claim = ExecutionClaim {
        claim_id: "fixture-claim".into(),
        task_id: holder.id.clone(),
        request_id: "fixture-request".into(),
        executed_on: ExecutionLocation {
            machine_id: "fixture-machine".into(),
            machine_name: None,
        },
        run_context: AdmissionRunContext {
            run_id: "fixture-run".into(),
            job_name: "fixture".into(),
            machine_name: None,
        },
        footprint: vec!["file:shared.txt".into()],
        reservation_id: "reservation-expired-fixture".into(),
        reservation_expires_at: (Utc::now() - chrono::Duration::minutes(1)).to_rfc3339(),
        phase: ExecutionClaimPhase::Running,
        repair: None,
    };
    let workspace_id = runtime.base().workspace_id().unwrap();
    let connection =
        rusqlite::Connection::open(runtime.base().global_root().join("orbit.db")).unwrap();
    connection.execute(
        "INSERT INTO task_coordination_rows(workspace_id, kind, row_id, payload_json, journal_id, created_at)
         VALUES (?1, 'distributed-execution-claim-v1', ?2, ?3, 'fixture', ?4)",
        rusqlite::params![workspace_id, claim.claim_id, serde_json::to_string(&claim).unwrap(), Utc::now().to_rfc3339()],
    ).unwrap();
    let grant = |pipeline| {
        if pipeline {
            reserve_locks(&runtime, &review.id)
        } else {
            as_operator(
                &runtime,
                "orbit.task.locks.reserve",
                json!({"task_ids": [review.id]}),
            )
        }
    };
    for pipeline in [false, true] {
        let refused = grant(pipeline);
        assert_eq!(refused["reserved"], false, "{refused}");
        assert!(refused["reservation_id"].is_null());
        assert!(
            refused["conflicts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|conflict| {
                    conflict["file"] == "file:shared.txt" && conflict["held_by_id"] == holder.id
                }),
            "the expired reservation leaves its frozen footprint protected: {refused}"
        );
    }
    claim.phase = ExecutionClaimPhase::Revoked;
    connection
        .execute(
            "UPDATE task_coordination_rows SET payload_json=?1 WHERE workspace_id=?2 AND row_id=?3",
            rusqlite::params![
                serde_json::to_string(&claim).unwrap(),
                workspace_id,
                claim.claim_id
            ],
        )
        .unwrap();
    for pipeline in [false, true] {
        let granted = grant(pipeline);
        assert_eq!(granted["reserved"], true, "{granted}");
        assert_eq!(granted["reserved_files"], json!([]));
        assert!(granted["reservation_id"].is_string());
    }
}

fn no_diff_grants_wait_for_persistent_holders_then_hold_no_files() {
    for reservation_only_task in [false, true] {
        let (_root, runtime, repo) = runtime();
        std::fs::write(repo.join("shared.txt"), "fixture\n").unwrap();
        let review = seed(
            &runtime,
            Seed {
                tags: &["no-diff-expected"],
                context_files: Some(&["file:shared.txt"]),
                ..Seed::default()
            },
        );
        let ordinary = seed(
            &runtime,
            Seed {
                context_files: Some(&["file:shared.txt"]),
                ..Seed::default()
            },
        );
        let input = if reservation_only_task {
            // A backlog task has a reservation, but no active envelope lock.
            json!({"task_ids": [ordinary.id], "ttl_seconds": 120})
        } else {
            json!({"files": ["file:shared.txt"], "ttl_seconds": 120})
        };
        let holder = as_operator(&runtime, "orbit.task.locks.reserve", input);
        assert_eq!(holder["reserved"], true, "{holder}");
        assert_eq!(holder["reserved_files"], json!(["file:shared.txt"]));
        assert_eq!(
            holder,
            json!({
                "reserved": true,
                "reservation_id": holder["reservation_id"],
                "expires_at": holder["expires_at"],
                "reserved_files": ["file:shared.txt"],
            }),
            "ordinary tool grants must omit gate-only defaults"
        );
        let holder_id = holder["reservation_id"].as_str().unwrap();
        let public_grant = || {
            as_operator(
                &runtime,
                "orbit.task.locks.reserve",
                json!({"task_ids": [review.id], "ttl_seconds": 120}),
            )
        };
        for (step, refused) in [
            (false, public_grant()),
            (true, reserve_locks(&runtime, &review.id)),
        ] {
            let mut expected = json!({"reserved": false, "conflicts": [{
                "file": "file:shared.txt", "held_by": "reservation", "held_by_id": holder_id,
            }]});
            if step {
                expected["waiting_on_deps"] = json!([]);
                expected["footprint_deferred"] = json!(false);
            }
            assert_eq!(
                refused, expected,
                "tool and step denials preserve their distinct defaults"
            );
            assert_eq!(refused["reserved"], false, "{refused}");
            assert!(refused["reservation_id"].is_null(), "{refused}");
            assert!(
                refused["conflicts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|conflict| {
                        conflict["held_by"] == "reservation" && conflict["held_by_id"] == holder_id
                    }),
                "the original context must see the persistent holder: {refused}"
            );
        }
        if reservation_only_task {
            // Move the fixture lease into the past without releasing it.
            // The grant must expire the row in its own transaction.
            let connection =
                rusqlite::Connection::open(runtime.base().global_root().join("orbit.db")).unwrap();
            let expires_at = Utc::now() - chrono::Duration::minutes(1);
            assert_eq!(connection.execute(
                "UPDATE task_reservations SET created_at=?1, expires_at=?2 WHERE reservation_id=?3",
                rusqlite::params![(expires_at - chrono::Duration::minutes(1)).to_rfc3339(), expires_at.to_rfc3339(), holder_id],
            ).unwrap(), 1);
        } else {
            let release = as_operator(
                &runtime,
                "orbit.task.locks.release",
                json!({"reservation_id": holder_id}),
            );
            assert_eq!(release["released"], true, "{release}");
        }
        for (step, granted) in [
            (false, public_grant()),
            (true, reserve_locks(&runtime, &review.id)),
        ] {
            let mut expected = json!({
                "reserved": true, "reservation_id": granted["reservation_id"],
                "expires_at": granted["expires_at"], "reserved_files": [],
            });
            if step {
                expected["conflicts"] = json!([]);
                expected["waiting_on_deps"] = json!([]);
                expected["footprint_deferred"] = json!(false);
            }
            assert_eq!(
                granted, expected,
                "tool and step grants preserve their distinct defaults"
            );
            assert_eq!(granted["reserved"], true, "{granted}");
            assert_eq!(granted["reserved_files"], json!([]), "{granted}");
            let id = granted["reservation_id"]
                .as_str()
                .expect("releasable empty grant");
            let listed = as_operator(&runtime, "orbit.task.locks", json!({}));
            let stored = listed["by_reservation"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["reservation_id"] == id)
                .unwrap();
            assert_eq!(stored["files"], json!([]), "{stored}");
        }
        let later = reserve_locks(&runtime, &ordinary.id);
        assert_eq!(
            later["reserved"], true,
            "empty grants do not block later work: {later}"
        );
        assert_eq!(later["reserved_files"], json!(["file:shared.txt"]));
        let explicit = as_operator(
            &runtime,
            "orbit.task.locks.reserve",
            json!({"files": ["file:shared.txt"]}),
        );
        assert_eq!(
            explicit["reserved"], false,
            "ordinary grants still exclude explicit files: {explicit}"
        );
    }
}

#[test]
fn closing_rescued_blocked_task_through_the_task_tool_succeeds_without_force_while_another_run_holds_overlapping_claim()
 {
    if !isolated(
        "dispatch_admission::reservation_grants::closing_rescued_blocked_task_through_the_task_tool_succeeds_without_force_while_another_run_holds_overlapping_claim",
    ) {
        return;
    }
    let (_root, runtime, repo) = runtime();
    std::fs::write(repo.join("shared.txt"), "fixture\n").unwrap();

    let holder = seed(
        &runtime,
        Seed {
            title: "claim holder",
            status: TaskStatus::InProgress,
            context_files: Some(&["file:shared.txt"]),
            ..Seed::default()
        },
    );

    let claim = ExecutionClaim {
        claim_id: "claim-active".into(),
        task_id: holder.id.clone(),
        request_id: "req-active".into(),
        executed_on: ExecutionLocation {
            machine_id: "machine-1".into(),
            machine_name: None,
        },
        run_context: AdmissionRunContext {
            run_id: "jrun-holder-42".into(),
            job_name: "test-job".into(),
            machine_name: None,
        },
        footprint: vec!["file:shared.txt".into()],
        reservation_id: "res-active".into(),
        reservation_expires_at: (Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
        phase: ExecutionClaimPhase::Running,
        repair: None,
    };
    let workspace_id = runtime.base().workspace_id().unwrap();
    let connection =
        rusqlite::Connection::open(runtime.base().global_root().join("orbit.db")).unwrap();
    connection
        .execute(
            "INSERT INTO task_coordination_rows(workspace_id, kind, row_id, payload_json, journal_id, created_at)
             VALUES (?1, 'distributed-execution-claim-v1', ?2, ?3, 'fixture', ?4)",
            rusqlite::params![
                workspace_id,
                claim.claim_id,
                serde_json::to_string(&claim).unwrap(),
                Utc::now().to_rfc3339()
            ],
        )
        .unwrap();
    let assert_names_claim = |refusal: &OrbitError, case: &str| {
        let message = refusal.to_string();
        assert!(
            message.contains("task footprint overlaps an execution claim")
                && message.contains(&holder.id)
                && message.contains("jrun-holder-42"),
            "{case}: the refusal must name the overlapping claim's task and run: {message}"
        );
    };

    let rescued = seed(
        &runtime,
        Seed {
            title: "rescued task",
            status: TaskStatus::Blocked,
            context_files: Some(&["file:shared.txt"]),
            ..Seed::default()
        },
    );
    let summary = "rescued work already landed by hand";
    let task_update = |capability, input: Value| {
        orbit_core::test_support::EngineHost::new(&runtime).run_tool_with_context(
            "orbit.task.update",
            input,
            ToolContext {
                session_context: ToolSessionContext {
                    effective_capabilities: BTreeSet::from([capability]),
                    ..ToolSessionContext::default()
                },
                ..ToolContext::default()
            },
        )
    };

    // Moving the blocked task into in-progress starts work on its files
    // unless an operator, naming no agent identity, closes it out with an
    // execution summary.
    for (case, capability, input) in [
        (
            "an agent session closing out",
            McpCapability::Agent,
            json!({"id": rescued.id, "status": "in-progress", "execution_summary": summary, "model": "claude"}),
        ),
        (
            "an operator session naming an agent model",
            McpCapability::Operator,
            json!({"id": rescued.id, "status": "in-progress", "execution_summary": summary, "model": "claude"}),
        ),
        (
            "an operator restart without an execution summary",
            McpCapability::Operator,
            json!({"id": rescued.id, "status": "in-progress"}),
        ),
    ] {
        let refusal = task_update(capability, input)
            .expect_err("a start of work on an overlapping claim's files is refused");
        assert_names_claim(&refusal, case);
        assert_eq!(
            task::get_task(runtime.stored(), &rescued.id)
                .unwrap()
                .status,
            TaskStatus::Blocked,
            "{case}: a refused start leaves the task blocked"
        );
    }

    // A proposed pickup must report the approval that precedes a refused start.
    let proposed = seed(
        &runtime,
        Seed {
            title: "proposed candidate",
            status: TaskStatus::Proposed,
            context_files: Some(&["file:shared.txt"]),
            ..Seed::default()
        },
    );
    let refusal = task_update(
        McpCapability::Agent,
        json!({"id": proposed.id, "status": "in-progress", "plan": "Implement the work", "model": "claude"}),
    )
    .expect_err("an overlapping claim refuses the pickup");
    assert_names_claim(&refusal, "a proposed pickup");
    assert_eq!(
        task::get_task(runtime.stored(), &proposed.id)
            .unwrap()
            .status,
        TaskStatus::Backlog
    );
    let message = refusal.to_string();
    assert!(
        message.contains("approval was recorded")
            && message.contains("backlog")
            && message.contains("drain"),
        "partial approval and recovery must be explicit: {message}"
    );

    // A drain-side start of other work on the same files is refused too.
    let candidate = seed(
        &runtime,
        Seed {
            title: "candidate to start",
            status: TaskStatus::Backlog,
            context_files: Some(&["file:shared.txt"]),
            ..Seed::default()
        },
    );
    let start_refusal = task::start_task(&runtime, &candidate.id, None, None)
        .expect_err("start_task must be refused when footprint overlaps an active claim");
    assert_names_claim(&start_refusal, "a drain-side start");

    // The operator's close-out: blocked -> in-progress -> review -> done
    // through the registered tool, with no `force`.
    for (input, status) in [
        (
            json!({"id": rescued.id, "status": "in-progress", "execution_summary": summary}),
            "in-progress",
        ),
        (json!({"id": rescued.id, "status": "review"}), "review"),
        (json!({"id": rescued.id, "status": "done"}), "done"),
    ] {
        let written = as_operator(&runtime, "orbit.task.update", input);
        assert_eq!(written["status"], status, "{written}");
    }
    let closed = task::get_task(runtime.stored(), &rescued.id).unwrap();
    assert_eq!(closed.execution_summary, summary);
    assert!(
        !task::get_task_history(runtime.stored(), &rescued.id)
            .unwrap()
            .iter()
            .any(|entry| entry.event == "started" || entry.event == "forced"),
        "a rescue close neither starts work nor overrides the lifecycle"
    );
}

#[test]
fn proposed_pickup_preserves_typed_store_error_when_start_write_fails_after_approval() {
    if !isolated(
        "dispatch_admission::reservation_grants::proposed_pickup_preserves_typed_store_error_when_start_write_fails_after_approval",
    ) {
        return;
    }
    let (_root, runtime, repo) = runtime();
    std::fs::write(repo.join("shared.txt"), "fixture\n").unwrap();

    let holder = seed(
        &runtime,
        Seed {
            title: "claim holder",
            status: TaskStatus::InProgress,
            context_files: Some(&["file:shared.txt"]),
            ..Seed::default()
        },
    );
    let claim = ExecutionClaim {
        claim_id: "claim-store-fixture".into(),
        task_id: holder.id.clone(),
        request_id: "req-store-fixture".into(),
        executed_on: ExecutionLocation {
            machine_id: "machine-1".into(),
            machine_name: None,
        },
        run_context: AdmissionRunContext {
            run_id: "jrun-store-fixture".into(),
            job_name: "test-job".into(),
            machine_name: None,
        },
        footprint: vec!["file:shared.txt".into()],
        reservation_id: "res-store-fixture".into(),
        reservation_expires_at: (Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
        phase: ExecutionClaimPhase::Running,
        repair: None,
    };
    let workspace_id = runtime.base().workspace_id().unwrap();
    let connection =
        rusqlite::Connection::open(runtime.base().global_root().join("orbit.db")).unwrap();
    connection
        .execute(
            "INSERT INTO task_coordination_rows(workspace_id, kind, row_id, payload_json, journal_id, created_at)
             VALUES (?1, 'distributed-execution-claim-v1', ?2, ?3, 'fixture', ?4)",
            rusqlite::params![
                workspace_id,
                claim.claim_id,
                serde_json::to_string(&claim).unwrap(),
                Utc::now().to_rfc3339()
            ],
        )
        .unwrap();

    let proposed = seed(
        &runtime,
        Seed {
            title: "proposed store candidate",
            status: TaskStatus::Proposed,
            context_files: Some(&["file:shared.txt"]),
            ..Seed::default()
        },
    );

    // Unbind the checkout so the start write's footprint guard fails with a
    // typed store error after the approval write has committed. The approval
    // targets `backlog`, which needs no checkout, so it still lands.
    let registry_path = runtime
        .base()
        .global_root()
        .join("tasks")
        .join("index.sqlite");
    let registry = rusqlite::Connection::open(&registry_path).unwrap();
    assert_eq!(
        registry
            .execute(
                "DELETE FROM workspace_checkout_bindings WHERE workspace_id = ?1",
                rusqlite::params![workspace_id],
            )
            .unwrap(),
        1,
        "the fixture checkout binding must exist to unbind it"
    );

    let refusal = task::start_task(&runtime, &proposed.id, None, None)
        .expect_err("a start write without a checkout binding is a typed store error");
    assert!(
        matches!(refusal, OrbitError::Store(_)),
        "a non-InvalidInput post-approval failure must keep its variant: {refusal:?}"
    );
    assert!(
        !refusal.is_lock_busy(),
        "a store error is not lock-busy: {refusal:?}"
    );
    assert_eq!(
        refusal.storage_layer(),
        Some(orbit_common::StorageLayer::Store),
        "the store class must survive the approval context: {refusal:?}"
    );
    let message = refusal.to_string();
    assert!(
        message.contains("claimed workspace checkout is unavailable"),
        "the typed store cause must survive: {message}"
    );
    assert!(
        message.contains("approval was recorded")
            && message.contains("backlog")
            && message.contains("drain"),
        "partial approval and recovery must be explicit: {message}"
    );
    assert_eq!(
        task::get_task(runtime.stored(), &proposed.id)
            .unwrap()
            .status,
        TaskStatus::Backlog,
        "the approval write commits before the typed start failure"
    );
}

/// The deferred footprint a resumed published delivery takes before its first
/// edit must outlive the whole resolved edit budget [ORB-23568]: the shipped
/// 6h implement default and 12h `workflow.activity_timeouts` overrides, which
/// the gate's 13h child dispatch wait already covers. At 4h a resumed run
/// editing past its fourth hour lost its files mid-activity while the gate
/// still considered the child live, so another task could reserve and edit
/// the same footprint concurrently.
#[test]
fn deferred_footprint_reservation_outlives_the_resolved_edit_budget() {
    const TEST: &str = "dispatch_admission::reservation_grants::deferred_footprint_reservation_outlives_the_resolved_edit_budget";
    if !isolated(TEST) {
        return;
    }
    let (_root, runtime, repo) = runtime();
    std::fs::write(repo.join("shared.txt"), "fixture\n").unwrap();
    let task = seed(
        &runtime,
        Seed {
            context_files: Some(&["file:shared.txt"]),
            ..Seed::default()
        },
    );
    let run = running_run(
        &runtime,
        "task_pr_pipeline",
        json!({"task_ids": [task.id], "footprint_deferred": true, "footprint_wait_seconds": 0}),
    );
    orbit_core::test_support::EngineHost::new(&runtime)
        .acquire_deferred_footprint(&run, "agent_implement")
        .expect("the leaf takes its deferred footprint through the dispatch boundary");
    let locks = as_operator(&runtime, "orbit.task.locks", json!({}));
    let reservation = locks["by_reservation"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["owner_run_id"] == run)
        .unwrap_or_else(|| panic!("the leaf holds a file reservation: {locks}"));
    assert_eq!(
        reservation["files"],
        json!(["file:shared.txt"]),
        "{reservation}"
    );
    // The bounds the TTL must cover, read from the shipped declarations the
    // gate already uses — never a copy of the constant under test.
    let activity: serde_yaml::Value = serde_yaml::from_str(include_str!(
        "../../../assets/activities/agent_implement.yaml"
    ))
    .expect("shipped implementation activity");
    let shipped = activity["spec"]["wall_clock_timeout_seconds"]
        .as_u64()
        .expect("declared implement timeout");
    let gate: serde_yaml::Value =
        serde_yaml::from_str(include_str!("../../../assets/jobs/task_gate_pipeline.yaml"))
            .expect("shipped gate pipeline");
    let gate_wait = gate["spec"]["default_input"]["dispatch_timeout_seconds"]
        .as_u64()
        .expect("declared gate child wait");
    let created: DateTime<Utc> = reservation["created_at"]
        .as_str()
        .expect("reservation creation time")
        .parse()
        .expect("rfc3339 creation time");
    let expires: DateTime<Utc> = reservation["expires_at"]
        .as_str()
        .expect("reservation expiry time")
        .parse()
        .expect("rfc3339 expiry time");
    let ttl = expires - created;
    assert!(
        ttl >= chrono::Duration::seconds(shipped as i64),
        "ORB-23568: the deferred footprint must outlive the shipped {shipped}s implement budget, got {ttl}: {reservation}"
    );
    assert!(
        ttl >= chrono::Duration::seconds(43200),
        "ORB-23568: the deferred footprint must outlive the 43200s workflow.activity_timeouts maximum, got {ttl}: {reservation}"
    );
    assert!(
        ttl >= chrono::Duration::seconds(gate_wait as i64 - 60),
        "ORB-23568: the deferred footprint must cover the gate's {gate_wait}s child dispatch wait, got {ttl}: {reservation}"
    );
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    no_diff_grants_check_frozen_claims_after_reservation_expiry_scenarios,
    no_diff_grants_check_frozen_claims_after_reservation_expiry,
    no_diff_grants_wait_for_persistent_holders_then_hold_no_files
);
