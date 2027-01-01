//! Production-shaped legacy reservations through the public operator route.

use orbit_core::app::task;
use orbit_core::app::task::TaskUpdateParams;
use orbit_engine::RunLifecycle;
use orbit_types::task::{TaskDecision, TaskHistoryEntry};
use orbit_types::workflow::{
    SourceRepairAdmission, SourceRepairReconciliation, source_repair_authorizations,
    source_repair_reservations,
};

use super::*;

const PLACEHOLDER: &str = "To be authored by executing agent at start time.";

fn plan(f: &Fixture, value: &str) {
    task::update_task_as_human(
        &f.runtime,
        &f.task,
        TaskUpdateParams {
            plan: Some(value.into()),
            ..Default::default()
        },
        "operator".into(),
    )
    .unwrap();
}

fn append(f: &Fixture, event: &str, value: Value) {
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                append_history: vec![TaskHistoryEntry {
                    actor: None,
                    at: Utc::now(),
                    by: "system".into(),
                    event: event.into(),
                    note: Some(value.to_string()),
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
}

/// Seed only an isolated host's historical record, never edit a real receipt.
/// Its shape is exactly the old post-reservation lifecycle failure.
fn legacy(f: &Fixture, missing: &str) -> (Value, Value) {
    plan(f, missing);
    let inspection = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        f.request("inspect"),
    )
    .unwrap();
    let request = super::inline_publication::rework(f);
    let payload = &request["source_repair"];
    let record = SourceRepairAdmission {
        request_key: "repair-1".into(),
        binding: serde_json::from_value(inspection["binding"].clone()).unwrap(),
        diagnosis: format!(
            "{}\n\nUnmet acceptance evidence:\n{}",
            payload["diagnosis"].as_str().unwrap(),
            payload["unmet_acceptance"].as_str().unwrap()
        ),
        unmet_acceptance: Some(payload["unmet_acceptance"].as_str().unwrap().into()),
        policy_digest: Some(inspection["policy_digest"].as_str().unwrap().into()),
        authorized_by: f
            .runtime
            .base()
            .actor()
            .resolve_write_label(None, None)
            .unwrap(),
        authorizer_provenance: "operator-override".into(),
        authorized_at: Utc::now(),
        attempt: orbit_types::workflow::pr_auto_fix_attempts(
            &task::get_task_history(f.runtime.stored(), &f.task).unwrap(),
            "17",
        )
        .unwrap()
        .len() as u32
            + 1,
        review: serde_json::from_value(inspection["review"].clone()).unwrap(),
        preserved_completion_hold: None,
    };
    let record = serde_json::to_value(record).unwrap();
    append(f, "source_repair_reserved", record.clone());
    (request, record)
}

fn reconcile(f: &Fixture, original: &Value) -> Value {
    let inspected = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        f.request("inspect"),
    )
    .unwrap();
    let mut request = super::inline_publication::rework(f);
    request["source_repair"]["action"] = json!("reconcile");
    request["source_repair"]["reservation_digest"] =
        inspected["reservation_digests"][original["request_key"].as_str().unwrap()].clone();
    request
}

fn snapshot(f: &Fixture) -> Value {
    json!({"task":task::get_task(f.runtime.stored(), &f.task).unwrap(),
        "history":task::get_task_history(f.runtime.stored(), &f.task).unwrap(),
        "runs":orbit_core::app::run::job_history(&f.runtime, "task_pr_pipeline").unwrap(),
        "source":
            orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id).unwrap(),
        "refs":git(&f.repo, &["ls-remote", "origin"])})
}

fn refuse(f: &Fixture, input: Value, case: &str) -> String {
    let before = snapshot(f);
    let error = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        input,
    )
    .unwrap_err()
    .to_string();
    assert_eq!(
        snapshot(f),
        before,
        "{case}: refusal must retain all evidence and admit nothing"
    );
    error
}

fn count_worker_starts(marker: &std::path::Path) {
    orbit_core::test_support::install_substitute_pipeline_worker([
        "sh".to_string(),
        "-c".into(),
        r#"printf 'started\n' >> "$1""#.into(),
        "source-repair-worker".into(),
        marker.to_string_lossy().into_owned(),
    ]);
}

fn legacy_plan_correction_gets_one_fresh_same_pr_authorization() {
    for (status, missing) in [(TaskStatus::Blocked, ""), (TaskStatus::Review, PLACEHOLDER)] {
        let (f, _, _) = super::inline_publication::supported_incident();
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    status: Some(status),
                    ..Default::default()
                },
            )
            .unwrap();
        let (old, original) = legacy(&f, missing);
        let receipts =
            orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id).unwrap();
        let before_runs =
            orbit_core::app::run::job_history(&f.runtime, "task_pr_pipeline").unwrap();
        let lineage_receipts = before_runs
            .iter()
            .map(|run| {
                (
                    run.run_id.clone(),
                    orbit_core::app::run::read_run_state(f.runtime.stored(), &run.run_id).unwrap(),
                )
            })
            .collect::<Vec<_>>();
        plan(
            &f,
            "Repair the observed compiler defect and validate the existing PR",
        );
        assert!(refuse(&f, old, "old consent").contains("stale"));
        let request = reconcile(&f, &original);
        let worker_starts = f._root.path().join("repair-worker-starts");
        count_worker_starts(&worker_starts);
        let barrier = std::sync::Barrier::new(2);
        let results = std::thread::scope(|scope| {
            let submit = || {
                barrier.wait();
                orbit_core::adapter::tool_execution::run_tool_as_human(
                    &f.runtime,
                    "orbit.workflow.run.resume",
                    request.clone(),
                )
                .unwrap()
            };
            let a = scope.spawn(submit);
            let b = scope.spawn(submit);
            (a.join().unwrap(), b.join().unwrap())
        });
        assert_eq!(results.0["run_id"], results.1["run_id"]);
        let id = results.0["run_id"].as_str().unwrap();
        f.wait(id);
        let again = orbit_core::adapter::tool_execution::run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            request,
        )
        .unwrap();
        assert_eq!(again["run_id"], id);
        assert_eq!(
            std::fs::read_to_string(&worker_starts).unwrap(),
            "started\n",
            "concurrent and lost-answer replays spawn only one worker"
        );
        assert_eq!(
            orbit_core::app::run::job_history(&f.runtime, "task_pr_pipeline")
                .unwrap()
                .len(),
            before_runs.len() + 1
        );
        let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        let reserved_entries: Vec<_> = history
            .iter()
            .filter(|e| e.event == "source_repair_reserved")
            .collect();
        assert_eq!(reserved_entries.len(), 1);
        assert_eq!(
            reserved_entries[0].decision, None,
            "seeded legacy fixture remains decisionless"
        );
        let reconciled_entries: Vec<_> = history
            .iter()
            .filter(|e| e.event == "source_repair_reconciled")
            .collect();
        assert_eq!(reconciled_entries.len(), 1);
        assert_eq!(
            history
                .iter()
                .filter(|e| e.event == "source_repair_linked")
                .count(),
            1
        );
        let originals = source_repair_reservations(&history).unwrap();
        assert_eq!(serde_json::to_value(&originals[0]).unwrap(), original);
        let authorized = source_repair_authorizations(&history).unwrap();
        let Some(TaskDecision::SourceRepairReconciled(reconciled_decision)) =
            &reconciled_entries[0].decision
        else {
            panic!(
                "expected typed SourceRepairReconciled decision, got {:?}",
                reconciled_entries[0].decision
            );
        };
        assert_eq!(reconciled_decision.reservation, originals[0]);
        assert_eq!(reconciled_decision.authorization, authorized[0]);
        let note_reconciliation: SourceRepairReconciliation =
            serde_json::from_str(reconciled_entries[0].note.as_deref().unwrap()).unwrap();
        assert_eq!(note_reconciliation, **reconciled_decision);
        assert_eq!(
            authorized[0].attempt, originals[0].attempt,
            "no second charge"
        );
        assert_ne!(
            authorized[0].binding.task_digest,
            originals[0].binding.task_digest
        );
        assert!(authorized[0].authorized_at >= originals[0].authorized_at);
        let run = orbit_core::app::run::show_job_run_observed(f.runtime.stored(), id).unwrap();
        assert_eq!(run.input.as_ref().unwrap()["completion"], "review");
        assert_eq!(run.input.as_ref().unwrap()["auto_fix"], false);
        assert_eq!(
            run.input.as_ref().unwrap()["__source_repair"],
            serde_json::to_value(&authorized[0]).unwrap()
        );
        f.start_actions(id);
        let setup = f.action(
            "worktree_setup",
            json!({"job_run_id":id,"task_ids":[f.task],"base":"main","base_sync":"remote"}),
        );
        let resumed = f.action("candidate_resume", json!({"job_run_id":id,"task_ids":[f.task],"workspace_path":setup["workspace_path"],"base_sha":setup["base_sha"],"prior_job_run_id":f.source.run_id}));
        assert_eq!(resumed["implement"], true);
        assert_eq!(resumed["prior_pull_request"], "17");
        assert_eq!(resumed["reused_head_sha"], f.head);
        assert_eq!(
            orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id).unwrap(),
            receipts
        );
        for (id, before) in lineage_receipts {
            assert_eq!(
                orbit_core::app::run::read_run_state(f.runtime.stored(), &id).unwrap(),
                before,
                "historical lineage receipts and deadlines remain immutable"
            );
        }
    }
}

fn reconciliation_lost_spawn_answer_does_not_admit_twice() {
    let (f, _, _) = super::inline_publication::supported_incident();
    let (_, original) = legacy(&f, "");
    plan(&f, "Repair the observed defect");
    let request = reconcile(&f, &original);
    let missing = f._root.path().join("missing-worker");
    orbit_core::test_support::install_substitute_pipeline_worker([missing
        .to_string_lossy()
        .into_owned()]);
    let error = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        request.clone(),
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("spawn pipeline worker"),
        "{error}"
    );
    let before_runs = orbit_core::app::run::job_history(&f.runtime, "task_pr_pipeline")
        .unwrap()
        .len();
    let worker_starts = f._root.path().join("unexpected-replay-worker");
    count_worker_starts(&worker_starts);
    let result = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        request.clone(),
    )
    .unwrap();
    assert_eq!(result["replayed"], true);
    assert_eq!(
        orbit_core::adapter::tool_execution::run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            request
        )
        .unwrap()["run_id"],
        result["run_id"]
    );
    assert_eq!(
        orbit_core::app::run::job_history(&f.runtime, "task_pr_pipeline")
            .unwrap()
            .len(),
        before_runs
    );
    assert!(
        !worker_starts.exists(),
        "a lost-start reply must never spawn a replacement worker"
    );
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    for event in ["source_repair_reserved", "source_repair_reconciled"] {
        assert_eq!(history.iter().filter(|e| e.event == event).count(), 1);
    }
}

fn reconciliation_refuses_adjacent_identity_and_meaning_drift() {
    let (f, _, _) = super::inline_publication::supported_incident();
    let (_, original) = legacy(&f, "");
    plan(&f, "Repair the observed defect");
    let request = reconcile(&f, &original);
    for field in [
        "task_digest",
        "source_digest",
        "source_run_id",
        "head_sha",
        "base_sha",
        "base_branch",
        "branch",
        "remote_url",
        "repository",
        "pull_request",
        "pull_request_url",
        "machine_id",
        "workspace_id",
        "superseded",
    ] {
        let mut changed = request.clone();
        changed["source_repair"]["binding"][field] = json!("changed");
        refuse(&f, changed, field);
    }
    for field in [
        "reservation_digest",
        "policy_digest",
        "diagnosis",
        "unmet_acceptance",
        "request_key",
    ] {
        let mut changed = request.clone();
        changed["source_repair"][field] = json!("changed");
        refuse(&f, changed, field);
    }
    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    for params in [
        TaskUpdateParams {
            title: Some("Other task meaning".into()),
            ..Default::default()
        },
        TaskUpdateParams {
            context_files: Some(vec!["file:other.txt".into()]),
            ..Default::default()
        },
        TaskUpdateParams {
            tags: Some(vec!["changed-meaning".into()]),
            ..Default::default()
        },
    ] {
        task::update_task_as_human(&f.runtime, &f.task, params, "operator".into()).unwrap();
        // Fresh inspection cannot bless unrelated meaning changes.
        let fresh = reconcile(&f, &original);
        refuse(&f, fresh, "unrelated task meaning");
        task::update_task_as_human(
            &f.runtime,
            &f.task,
            TaskUpdateParams {
                title: Some(task.title.clone()),
                context_files: Some(task.context_files.clone()),
                tags: Some(task.tags.clone()),
                ..Default::default()
            },
            "operator".into(),
        )
        .unwrap();
    }
    plan(&f, "");
    refuse(&f, reconcile(&f, &original), "uncorrected plan");
}

fn reconciliation_rechecks_live_authority_policy_and_lease() {
    let (mut f, _, _) = super::inline_publication::supported_incident();
    let (_, original) = legacy(&f, "");
    plan(&f, "Repair the observed defect");
    let request = reconcile(&f, &original);
    let before = snapshot(&f);
    let other = orbit_core::runtime::with_actor(
        f.runtime.clone(),
        orbit_core::runtime::context::ActorIdentity::human("human:another-operator"),
    );
    assert!(
        orbit_core::adapter::tool_execution::run_tool_as_human(
            &other,
            "orbit.workflow.run.resume",
            request.clone()
        )
        .is_err()
    );
    assert_eq!(snapshot(&f), before);
    let agent = orbit_core::runtime::with_actor(
        f.runtime.clone(),
        orbit_core::runtime::context::ActorIdentity::agent("codex"),
    );
    assert!(
        orbit_core::adapter::tool_execution::run_tool_as_human(
            &agent,
            "orbit.workflow.run.resume",
            request.clone()
        )
        .is_err()
    );
    assert_eq!(snapshot(&f), before);
    {
        use orbit_types::tool::{McpCapability, ToolSessionContext};
        let result = orbit_core::adapter::command::execute_tool_command_with_session_context(
            &f.runtime,
            "orbit.workflow.run.resume",
            request.clone(),
            None,
            None,
            ToolSessionContext {
                effective_capabilities: std::collections::BTreeSet::from([McpCapability::Operator]),
                ..Default::default()
            },
        );
        assert!(
            result.is_err(),
            "different authenticated provenance must refuse"
        );
        assert_eq!(snapshot(&f), before);
    }
    let answer: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    for (field, value) in [
        ("headRefOid", json!(f.base)),
        ("headRefName", json!("other")),
        ("number", json!(18)),
        ("url", json!("https://github.com/foreign/repo/pull/17")),
        ("autoMergeRequest", json!({"enabledAt":"now"})),
    ] {
        let mut changed = answer.clone();
        changed[field] = value;
        std::fs::write(&f.answer, changed.to_string()).unwrap();
        refuse(&f, request.clone(), field);
        std::fs::write(&f.answer, answer.to_string()).unwrap();
    }
    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    let successor = orbit_core::app::run::show_job_run_observed(
        f.runtime.stored(),
        task.job_run_id.as_deref().unwrap(),
    )
    .unwrap();
    for run in [f.source.clone(), successor] {
        for case in ["active", "claimed", "unfinished"] {
            let mut changed = run.clone();
            match case {
                "active" => changed.pid = Some(std::process::id()),
                "claimed" => changed.input.as_mut().unwrap()["claimed"] = json!(true),
                "unfinished" => changed.finished_at = None,
                _ => unreachable!(),
            }
            super::published_owner::save_run(&f, &changed);
            refuse(&f, request.clone(), case);
            super::published_owner::save_run(&f, &run);
        }
    }
    let foreign = orbit_core::runtime::with_automation_execution_location(
        f.runtime.clone(),
        Some(orbit_types::task::ExecutionLocation {
            machine_id: "hm_foreign".into(),
            machine_name: None,
        }),
    );
    let before = snapshot(&f);
    assert!(
        orbit_core::adapter::tool_execution::run_tool_as_human(
            &foreign,
            "orbit.workflow.run.resume",
            request.clone()
        )
        .is_err()
    );
    assert_eq!(
        snapshot(&f),
        before,
        "foreign authority must preserve all work"
    );
    let config = f.repo.join(".orbit/config.toml");
    let original_config = std::fs::read_to_string(&config).unwrap();
    std::fs::write(
        &config,
        original_config.replace("timing = \"off\"", "timing = \"before_landing\""),
    )
    .unwrap();
    f.runtime = orbit_core::runtime::with_automation_execution_location(
        orbit_core::composition::from_roots(&f._root.path().join("global"), &f.repo.join(".orbit"))
            .unwrap(),
        Some(orbit_types::task::ExecutionLocation {
            machine_id: "hm_fixture".into(),
            machine_name: None,
        }),
    );
    refuse(&f, request, "current policy drift");
}

fn reconciliation_refuses_missing_ambiguous_and_unreadable_run_evidence() {
    for case in ["missing", "ambiguous", "unreadable", "mismatched"] {
        let (f, _, _) = super::inline_publication::supported_incident();
        let (_, original) = legacy(&f, "");
        plan(&f, "Repair the observed defect");
        let request = reconcile(&f, &original);
        if case == "missing" {
            append(
                &f,
                "source_repair_linked",
                json!({"request_key":"repair-1","run_id":"missing-run"}),
            );
        } else {
            for _ in 0..if case == "ambiguous" { 2 } else { 1 } {
                let mut input =
                    json!({"task_ids":[f.task],"__source_repair":{"request_key":"repair-1"}});
                if case == "unreadable" {
                    input["__source_repair"] = json!({"binding":{}});
                }
                let mut run = orbit_core::test_support::EngineHost::new(&f.runtime)
                    .insert_job_run(
                        "task_pr_pipeline",
                        2,
                        Utc::now(),
                        Some(input),
                        Some(f.source.run_id.clone()),
                    )
                    .unwrap();
                run.state = JobRunState::Failed;
                run.finished_at = Some(Utc::now());
                super::published_owner::save_run(&f, &run);
            }
        }
        refuse(&f, request, case);
    }
}

fn reconciliation_cannot_replace_an_already_valid_plan() {
    let (f, _, _) = super::inline_publication::supported_incident();
    let (_, original) = legacy(&f, "A previously authorized real execution plan");
    plan(&f, "A different real execution plan");
    let error = refuse(&f, reconcile(&f, &original), "valid plan replacement");
    assert!(
        error.contains("only correction of an empty or placeholder plan"),
        "{error}"
    );
}

fn fresh_submit_and_reconcile_record_typed_source_repair_decisions() {
    // Fresh submit records TaskDecision::SourceRepairReserved alongside its JSON note
    // and preserves replay/digest behavior.
    {
        let (f, _, _) = super::inline_publication::supported_incident();
        plan(
            &f,
            "Repair the observed compiler defect and validate the existing PR",
        );
        let worker_starts = f._root.path().join("typed-submit-worker-starts");
        count_worker_starts(&worker_starts);
        let request = super::inline_publication::rework(&f);
        let submitted = orbit_core::adapter::tool_execution::run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            request.clone(),
        )
        .unwrap();
        let id = submitted["run_id"].as_str().unwrap();
        f.wait(id);

        let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        let reserved_entries: Vec<_> = history
            .iter()
            .filter(|e| e.event == "source_repair_reserved")
            .collect();
        assert_eq!(reserved_entries.len(), 1);
        let Some(TaskDecision::SourceRepairReserved(reserved_decision)) =
            &reserved_entries[0].decision
        else {
            panic!(
                "expected typed SourceRepairReserved decision, got {:?}",
                reserved_entries[0].decision
            );
        };
        let note_admission: SourceRepairAdmission =
            serde_json::from_str(reserved_entries[0].note.as_deref().unwrap()).unwrap();
        assert_eq!(note_admission, **reserved_decision);
        assert_eq!(
            source_repair_reservations(&history).unwrap(),
            vec![(**reserved_decision).clone()]
        );
        assert_eq!(
            source_repair_authorizations(&history).unwrap(),
            vec![(**reserved_decision).clone()]
        );
        let run = orbit_core::app::run::show_job_run_observed(f.runtime.stored(), id).unwrap();
        assert_eq!(
            run.input.as_ref().unwrap()["__source_repair"],
            serde_json::to_value(reserved_decision.as_ref()).unwrap()
        );
        let replay = orbit_core::adapter::tool_execution::run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            request,
        )
        .unwrap();
        assert_eq!(replay["run_id"], id);
        assert_eq!(replay["replayed"], true);
        assert_eq!(
            std::fs::read_to_string(&worker_starts).unwrap(),
            "started\n"
        );
    }

    // Reconciling a typed source_repair_reserved entry preserves reservation_digests
    // and records TaskDecision::SourceRepairReconciled alongside its JSON note.
    {
        let (f2, _, _) = super::inline_publication::supported_incident();
        plan(&f2, "");
        let inspection = orbit_core::adapter::tool_execution::run_tool_as_human(
            &f2.runtime,
            "orbit.workflow.run.resume",
            f2.request("inspect"),
        )
        .unwrap();
        let rework_req = super::inline_publication::rework(&f2);
        let payload = &rework_req["source_repair"];
        let typed_reservation = SourceRepairAdmission {
            request_key: "repair-1".into(),
            binding: serde_json::from_value(inspection["binding"].clone()).unwrap(),
            diagnosis: format!(
                "{}\n\nUnmet acceptance evidence:\n{}",
                payload["diagnosis"].as_str().unwrap(),
                payload["unmet_acceptance"].as_str().unwrap()
            ),
            unmet_acceptance: Some(payload["unmet_acceptance"].as_str().unwrap().into()),
            policy_digest: Some(inspection["policy_digest"].as_str().unwrap().into()),
            authorized_by: f2
                .runtime
                .base()
                .actor()
                .resolve_write_label(None, None)
                .unwrap(),
            authorizer_provenance: "operator-override".into(),
            authorized_at: Utc::now(),
            attempt: orbit_types::workflow::pr_auto_fix_attempts(
                &task::get_task_history(f2.runtime.stored(), &f2.task).unwrap(),
                "17",
            )
            .unwrap()
            .len() as u32
                + 1,
            review: serde_json::from_value(inspection["review"].clone()).unwrap(),
            preserved_completion_hold: None,
        };
        let expected_digest = orbit_common::security::release::sha256_hex(
            serde_json::to_vec(&typed_reservation).unwrap(),
        );
        orbit_core::test_support::EngineHost::new(&f2.runtime)
            .apply_task_automation_update(
                &f2.task,
                TaskAutomationUpdate {
                    append_history: vec![
                        TaskHistoryEntry::new(Utc::now(), "system", "source_repair_reserved")
                            .with_note(Some(serde_json::to_string(&typed_reservation).unwrap()))
                            .with_decision(Some(TaskDecision::SourceRepairReserved(Box::new(
                                typed_reservation.clone(),
                            )))),
                    ],
                    ..Default::default()
                },
            )
            .unwrap();
        plan(
            &f2,
            "Repair the observed compiler defect and validate the existing PR",
        );
        let inspected_after = orbit_core::adapter::tool_execution::run_tool_as_human(
            &f2.runtime,
            "orbit.workflow.run.resume",
            f2.request("inspect"),
        )
        .unwrap();
        assert_eq!(
            inspected_after["reservation_digests"]["repair-1"],
            json!(expected_digest)
        );
        let mut reconcile_req = super::inline_publication::rework(&f2);
        reconcile_req["source_repair"]["action"] = json!("reconcile");
        reconcile_req["source_repair"]["reservation_digest"] = json!(expected_digest);
        let worker_starts_2 = f2._root.path().join("typed-reconcile-worker-starts");
        count_worker_starts(&worker_starts_2);
        let reconciled_run = orbit_core::adapter::tool_execution::run_tool_as_human(
            &f2.runtime,
            "orbit.workflow.run.resume",
            reconcile_req,
        )
        .unwrap();
        f2.wait(reconciled_run["run_id"].as_str().unwrap());

        let history2 = task::get_task_history(f2.runtime.stored(), &f2.task).unwrap();
        let reconciled_entry = history2
            .iter()
            .find(|e| e.event == "source_repair_reconciled")
            .unwrap();
        let Some(TaskDecision::SourceRepairReconciled(reconciled_decision)) =
            &reconciled_entry.decision
        else {
            panic!(
                "expected typed SourceRepairReconciled decision, got {:?}",
                reconciled_entry.decision
            );
        };
        assert_eq!(reconciled_decision.reservation, typed_reservation);
        let authorized2 = source_repair_authorizations(&history2).unwrap();
        assert_eq!(authorized2, vec![reconciled_decision.authorization.clone()]);
        let note_reconciliation: SourceRepairReconciliation =
            serde_json::from_str(reconciled_entry.note.as_deref().unwrap()).unwrap();
        assert_eq!(note_reconciliation, **reconciled_decision);
    }
}

crate::scenario_table!(
    source_repair_reconciliation_scenarios,
    legacy_plan_correction_gets_one_fresh_same_pr_authorization,
    fresh_submit_and_reconcile_record_typed_source_repair_decisions,
    reconciliation_lost_spawn_answer_does_not_admit_twice,
    reconciliation_refuses_adjacent_identity_and_meaning_drift,
    reconciliation_rechecks_live_authority_policy_and_lease,
    reconciliation_refuses_missing_ambiguous_and_unreadable_run_evidence,
    reconciliation_cannot_replace_an_already_valid_plan
);

fn a_reservation_without_policy_is_not_policy_drift() {
    let f = Fixture::new();
    let mut input = f.submit(f.inspect());
    let result = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        input.clone(),
    )
    .unwrap();
    f.wait(result["run_id"].as_str().unwrap());
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    let record = source_repair_reservations(&history).unwrap().remove(0);
    assert!(record.policy_digest.is_none());
    input["source_repair"]["action"] = json!("reconcile");
    input["source_repair"]["reservation_digest"] = json!(
        orbit_common::security::release::sha256_hex(serde_json::to_vec(&record).unwrap())
    );
    let message = refuse(&f, input, "no policy digest");
    assert!(message.contains("no policy digest"), "{message}");
}

crate::scenario_table!(
    missing_policy_reservation,
    a_reservation_without_policy_is_not_policy_drift
);
