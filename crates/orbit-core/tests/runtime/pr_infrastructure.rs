//! Durable owner admission at the public host/store boundary.

use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_engine::ReviewGate;
use orbit_engine::RunLifecycle;
use orbit_engine::TaskAutomationUpdate;
use orbit_types::task::TaskDecision;
use orbit_types::workflow::{
    PR_INFRASTRUCTURE_RESERVED_EVENT, PrInfrastructureAdmission, PrInfrastructureEvidence,
    PrInfrastructureReservation, pr_infrastructure_reservations,
};
use serde_json::json;

fn owner_reservation_survives_concurrent_sibling_and_reopened_store() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let owner = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let task = task::add_task(
        &owner,
        TaskAddParams {
            title: "Workflow prerequisite recovery".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let evidence: PrInfrastructureEvidence = serde_json::from_value(json!({
        "repository":"orbit/test","repository_id":500,"pr_number":"42","head_sha":"a".repeat(40),"head_branch":"candidate","base_branch":"agent-main","base_sha":"b".repeat(40),
        "required":[{"context":"protected","app_id":900}],"missing":{"context":"protected","app_id":900},"app_id":900,"workflow_id":600,"workflow_path":".github/workflows/ci.yml","workflow_source":"jobs: {}","workflow_blob":"c".repeat(40),"workflow_job":"protected","prerequisite":"state","prerequisite_job_id":1000,"run_id":700,"run_attempt":1,"event":"pull_request","policy":{"effective_rules":[]},"provider":{},"run":{"id":700},"jobs":{"total_count":1},"log":"gh: Service Unavailable (HTTP 503)"
    })).unwrap();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let sibling = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let calls =
        [(owner.clone(), "source-run"), (sibling, "sibling-run")].map(|(host, execution)| {
            let barrier = barrier.clone();
            let evidence = evidence.clone();
            let id = task.id.to_string();
            std::thread::spawn(move || {
                barrier.wait();
                ReviewGate::admit_pr_infrastructure(
                    &orbit_core::test_support::EngineHost::new(&host),
                    execution,
                    &[id],
                    &evidence,
                )
                .unwrap()
            })
        });
    let outcomes = calls.map(|call| call.join().unwrap());
    assert_eq!(
        outcomes
            .iter()
            .filter(|answer| matches!(answer, PrInfrastructureAdmission::Reserved(_)))
            .count(),
        1,
        "the owner lock reserves before exactly one sibling can mutate"
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|answer| matches!(answer, PrInfrastructureAdmission::Observe(_)))
            .count(),
        1
    );
    let reopened = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let ids = vec![task.id.to_string()];
    assert!(matches!(
        ReviewGate::admit_pr_infrastructure(
            &orbit_core::test_support::EngineHost::new(&reopened),
            "resumed-run",
            &ids,
            &evidence
        )
        .unwrap(),
        PrInfrastructureAdmission::Observe(_)
    ));
    let history = task::get_task_history(reopened.stored(), &task.id).unwrap();
    let reservations = pr_infrastructure_reservations(&history).unwrap();
    assert_eq!(reservations.len(), 1);
    assert_eq!(
        reservations[0].evidence, evidence,
        "original policy/source/log evidence survives reopen"
    );
    let reserved_entry = history
        .iter()
        .find(|entry| entry.event == PR_INFRASTRUCTURE_RESERVED_EVENT)
        .expect("persisted infrastructure reservation entry");
    assert_eq!(
        reserved_entry.decision,
        Some(TaskDecision::PrInfrastructureReserved(Box::new(
            reservations[0].clone(),
        ))),
        "writer persists the typed decision atomically on the reservation event"
    );
    assert_eq!(
        reserved_entry.note.as_deref(),
        Some(serde_json::to_string(&reservations[0]).unwrap().as_str()),
        "writer retains the exact JSON note beside the typed decision"
    );
    let mut advanced = evidence.clone();
    advanced.run_attempt = 2;
    assert!(matches!(
        ReviewGate::admit_pr_infrastructure(
            &orbit_core::test_support::EngineHost::new(&reopened),
            "later-run",
            &ids,
            &advanced
        )
        .unwrap(),
        PrInfrastructureAdmission::Refused(_)
    ));
    let mut next_head = evidence.clone();
    next_head.head_sha = "d".repeat(40);
    assert!(matches!(
        ReviewGate::admit_pr_infrastructure(
            &orbit_core::test_support::EngineHost::new(&reopened),
            "next-head",
            &ids,
            &next_head
        )
        .unwrap(),
        PrInfrastructureAdmission::Refused(_)
    ));
    assert_eq!(
        task::get_task_history(reopened.stored(), &task.id).unwrap(),
        history,
        "observation/refusal never resets or consumes another attempt"
    );
    RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(&owner),
        &task.id,
        TaskAutomationUpdate {
            append_history: vec![orbit_types::task::TaskHistoryEntry {
                actor: None,
                at: chrono::Utc::now(),
                by: "system".into(),
                event: PR_INFRASTRUCTURE_RESERVED_EVENT.into(),
                note: Some("broken".into()),
                from_status: None,
                to_status: None,
                operation_id: None,
                decision: None,
                surface: None,
                caller: None,
            }],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        matches!(
            ReviewGate::admit_pr_infrastructure(
                &orbit_core::test_support::EngineHost::new(&reopened),
                "corrupt-ledger",
                &ids,
                &evidence
            )
            .unwrap(),
            PrInfrastructureAdmission::Refused(_)
        ),
        "a malformed ledger cannot grant a fresh budget"
    );

    // Pre-change note-only fixture replays identically across reopen, and a
    // mismatched decision refuses admission without awarding a new budget.
    let legacy_task = task::add_task(
        &owner,
        TaskAddParams {
            title: "Legacy note-only infrastructure recovery".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let legacy_reservation = PrInfrastructureReservation {
        execution: "legacy-run".into(),
        evidence: evidence.clone(),
    };
    let legacy_note = serde_json::to_string(&legacy_reservation).unwrap();
    RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(&owner),
        &legacy_task.id,
        TaskAutomationUpdate {
            append_history: vec![orbit_types::task::TaskHistoryEntry {
                actor: None,
                at: chrono::Utc::now(),
                by: "system".into(),
                event: PR_INFRASTRUCTURE_RESERVED_EVENT.into(),
                note: Some(legacy_note.clone()),
                from_status: None,
                to_status: None,
                operation_id: None,
                decision: None,
                surface: None,
                caller: None,
            }],
            ..Default::default()
        },
    )
    .unwrap();
    let reopened_legacy = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let legacy_ids = vec![legacy_task.id.clone()];
    assert_eq!(
        ReviewGate::admit_pr_infrastructure(
            &orbit_core::test_support::EngineHost::new(&reopened_legacy),
            "resumed-legacy",
            &legacy_ids,
            &evidence
        )
        .unwrap(),
        PrInfrastructureAdmission::Observe(legacy_reservation),
        "legacy note-only reservation observes the same evidence after reopen"
    );
    assert!(
        matches!(
            ReviewGate::admit_pr_infrastructure(
                &orbit_core::test_support::EngineHost::new(&reopened_legacy),
                "legacy-next-attempt",
                &legacy_ids,
                &advanced
            )
            .unwrap(),
            PrInfrastructureAdmission::Refused(_)
        ),
        "legacy note-only reservation still spends the cumulative budget"
    );
    RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(&reopened_legacy),
        &legacy_task.id,
        TaskAutomationUpdate {
            append_history: vec![orbit_types::task::TaskHistoryEntry {
                actor: None,
                at: chrono::Utc::now(),
                by: "system".into(),
                event: PR_INFRASTRUCTURE_RESERVED_EVENT.into(),
                note: Some(legacy_note),
                from_status: None,
                to_status: None,
                operation_id: None,
                decision: Some(TaskDecision::RunTransition {
                    run_id: "wrong-kind".into(),
                    failure: None,
                }),
                surface: None,
                caller: None,
            }],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        matches!(
            ReviewGate::admit_pr_infrastructure(
                &orbit_core::test_support::EngineHost::new(&reopened_legacy),
                "mismatched-decision",
                &legacy_ids,
                &evidence
            )
            .unwrap(),
            PrInfrastructureAdmission::Refused(_)
        ),
        "a mismatched decision refuses admission without consulting the note"
    );
}

fn base_update_reservation_is_shared_by_causes_and_survives_reopen() {
    use orbit_types::workflow::{
        PR_BASE_UPDATE_RESERVED_EVENT, PrBaseUpdateAdmission, PrBaseUpdateRefusal,
        PrBaseUpdateReservation, pr_base_update_reservations,
    };
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let owner = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let task = task::add_task(
        &owner,
        TaskAddParams {
            title: "Recover absent workflow emission".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let request = PrBaseUpdateReservation {
        execution: "first-run".into(),
        repository: "owner/repo".into(),
        pr_number: "42".into(),
        head_sha: "a".repeat(40),
        head_branch: "candidate".into(),
        base_branch: "main".into(),
        base_sha: "b".repeat(40),
        deadline_ms: 12345,
        evidence: json!({"policy":"frozen","cause":"absent"}),
    };
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let sibling = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let calls = [owner.clone(), sibling].map(|host| {
        let barrier = barrier.clone();
        let request = request.clone();
        let id = task.id.clone();
        std::thread::spawn(move || {
            barrier.wait();
            ReviewGate::admit_pr_base_update(
                &orbit_core::test_support::EngineHost::new(&host),
                &[id],
                &request,
            )
            .unwrap()
        })
    });
    let outcomes = calls.map(|call| call.join().unwrap());
    assert_eq!(
        outcomes
            .iter()
            .filter(|r| matches!(r, PrBaseUpdateAdmission::Reserved))
            .count(),
        1,
        "one owner lock reserves one provider mutation"
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|r| matches!(r, PrBaseUpdateAdmission::Observe(_)))
            .count(),
        1
    );
    let reopened = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let ids = vec![task.id.clone()];
    let mut resumed = request.clone();
    resumed.execution = "resumed-sibling".into();
    resumed.deadline_ms = 99999;
    let PrBaseUpdateAdmission::Observe(recorded) = ReviewGate::admit_pr_base_update(
        &orbit_core::test_support::EngineHost::new(&reopened),
        &ids,
        &resumed,
    )
    .unwrap() else {
        panic!("resume observes the one reservation");
    };
    assert_eq!(
        *recorded, request,
        "restart cannot extend the original deadline or spend again"
    );
    for field in ["head", "policy", "cause"] {
        let mut changed = resumed.clone();
        match field {
            "head" => changed.head_sha = "c".repeat(40),
            "policy" => changed.evidence["policy"] = json!("changed"),
            _ => changed.evidence["cause"] = json!("inherited"),
        }
        assert!(
            matches!(
                ReviewGate::admit_pr_base_update(
                    &orbit_core::test_support::EngineHost::new(&reopened),
                    &ids,
                    &changed
                )
                .unwrap(),
                PrBaseUpdateAdmission::Refused(PrBaseUpdateRefusal::BudgetSpent { .. })
            ),
            "{field} cannot reset the inherited/absent cumulative budget"
        );
    }
    let history = task::get_task_history(reopened.stored(), &task.id).unwrap();
    assert_eq!(
        pr_base_update_reservations(&history).unwrap(),
        vec![request.clone()]
    );
    let reserved_entry = history
        .iter()
        .find(|entry| entry.event == PR_BASE_UPDATE_RESERVED_EVENT)
        .expect("persisted base update reservation entry");
    assert_eq!(
        reserved_entry.decision,
        Some(TaskDecision::PrBaseUpdateReserved(request.clone())),
        "writer persists the typed decision atomically on the reservation event"
    );
    assert_eq!(
        reserved_entry.note.as_deref(),
        Some(serde_json::to_string(&request).unwrap().as_str()),
        "writer retains the exact JSON note beside the typed decision"
    );
    RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(&reopened),
        &task.id,
        TaskAutomationUpdate {
            append_history: vec![orbit_types::task::TaskHistoryEntry {
                actor: None,
                at: chrono::Utc::now(),
                by: "fixture".into(),
                event: PR_BASE_UPDATE_RESERVED_EVENT.into(),
                note: Some("{broken".into()),
                from_status: None,
                to_status: None,
                operation_id: None,
                decision: None,
                surface: None,
                caller: None,
            }],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        matches!(
            ReviewGate::admit_pr_base_update(
                &orbit_core::test_support::EngineHost::new(&reopened),
                &ids,
                &resumed
            )
            .unwrap(),
            PrBaseUpdateAdmission::Refused(PrBaseUpdateRefusal::UnreadableHistory(_))
        ),
        "unreadable history cannot grant a new budget"
    );

    // Pre-change note-only fixture replays identically across reopen, and a
    // mismatched decision refuses admission without awarding a new budget.
    let legacy_task = task::add_task(
        &owner,
        TaskAddParams {
            title: "Legacy note-only base update recovery".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let legacy_note = serde_json::to_string(&request).unwrap();
    RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(&owner),
        &legacy_task.id,
        TaskAutomationUpdate {
            append_history: vec![orbit_types::task::TaskHistoryEntry {
                actor: None,
                at: chrono::Utc::now(),
                by: "system".into(),
                event: PR_BASE_UPDATE_RESERVED_EVENT.into(),
                note: Some(legacy_note.clone()),
                from_status: None,
                to_status: None,
                operation_id: None,
                decision: None,
                surface: None,
                caller: None,
            }],
            ..Default::default()
        },
    )
    .unwrap();
    let reopened_legacy = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let legacy_ids = vec![legacy_task.id.clone()];
    assert_eq!(
        ReviewGate::admit_pr_base_update(
            &orbit_core::test_support::EngineHost::new(&reopened_legacy),
            &legacy_ids,
            &resumed
        )
        .unwrap(),
        PrBaseUpdateAdmission::Observe(Box::new(request.clone())),
        "legacy note-only reservation observes the same evidence after reopen"
    );
    let mut next_head = resumed.clone();
    next_head.head_sha = "d".repeat(40);
    assert!(
        matches!(
            ReviewGate::admit_pr_base_update(
                &orbit_core::test_support::EngineHost::new(&reopened_legacy),
                &legacy_ids,
                &next_head
            )
            .unwrap(),
            PrBaseUpdateAdmission::Refused(PrBaseUpdateRefusal::BudgetSpent { .. })
        ),
        "legacy note-only reservation still spends the cumulative budget"
    );
    RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(&reopened_legacy),
        &legacy_task.id,
        TaskAutomationUpdate {
            append_history: vec![orbit_types::task::TaskHistoryEntry {
                actor: None,
                at: chrono::Utc::now(),
                by: "system".into(),
                event: PR_BASE_UPDATE_RESERVED_EVENT.into(),
                note: Some(legacy_note),
                from_status: None,
                to_status: None,
                operation_id: None,
                decision: Some(TaskDecision::RunTransition {
                    run_id: "wrong-kind".into(),
                    failure: None,
                }),
                surface: None,
                caller: None,
            }],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        matches!(
            ReviewGate::admit_pr_base_update(
                &orbit_core::test_support::EngineHost::new(&reopened_legacy),
                &legacy_ids,
                &resumed
            )
            .unwrap(),
            PrBaseUpdateAdmission::Refused(PrBaseUpdateRefusal::UnreadableHistory(_))
        ),
        "a mismatched decision refuses admission without consulting the note"
    );
}

super::scenario_table!(
    durable_infrastructure_admission,
    owner_reservation_survives_concurrent_sibling_and_reopened_store,
    base_update_reservation_is_shared_by_causes_and_survives_reopen
);
