//! Pilot/owner-pull interleavings at the real owner tool boundary.

mod owner_evidence;

use orbit_core::app::task;
use orbit_engine::Dispatch;

use super::*;

fn action(pair: &Pair, name: &str, input: Value) -> Value {
    orbit_core::test_support::EngineHost::new(&pair.wire.owner)
        .run_deterministic(name, &json!({}), &input, ToolContext::default())
        .unwrap()
}

fn prepare(pair: &Pair, task_id: &str) -> Value {
    action(
        pair,
        "prepare_task_pilot",
        json!({
            "workspace_path": pair.owner_repo, "task_ids": [task_id], "base_branch": "main",
            "force_no_diff": true,
        }),
    )
}

fn pilot_can_record_a_claimed_prerequisite_without_mutating_it() {
    let pair = Pair::new(2);
    let dependent = &pair.tasks[1];
    task::update_task_as_human(
        &pair.wire.owner,
        dependent,
        task::TaskUpdateParams {
            status: Some(orbit_types::task::TaskStatus::Proposed),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .unwrap();
    let drain = pair.start_drain();
    let leaf = pair.queued_leaf(&drain, 1);
    let blocker = &pair.tasks[0];
    assert_eq!(pair.claimed_task(&leaf), *blocker);
    let before = pair.owner_task(blocker);
    for _ in 0..2 {
        let prepared = prepare(&pair, dependent);
        let output = action(
            &pair,
            "apply_task_pilot_results",
            json!({
                "workspace_path": pair.owner_repo, "prepared": prepared,
                "results": [{"partition_index": 0, "task_ids": [dependent], "tasks": [{
                    "task_id": dependent, "context_files_after": ["file:src/f1.rs"],
                    "disposition": "selectors", "recommended_crew": "fixture",
                    "recommended_complexity": "low", "confidence": "high",
                    "assessment_rationale": "The second file contains the repair.",
                    "validation_approach": "Inspect dependency admission.",
                    "evidence_gaps": [], "reassessment_triggers": [],
                    "blocked_by": [format!("Wait for {blocker} to land")],
                    "adr_conflicts": [], "utility_warnings": [], "surface_warnings": [],
                    "duplicate_of": null, "already_landed": null,
                }]}],
            }),
        );
        assert_eq!(output["status"], "succeeded", "{output}");
        assert_eq!(output["applied_count"], 1, "{output}");
        assert_eq!(
            task::get_task(pair.wire.owner.stored(), dependent)
                .unwrap()
                .dependencies()
                .as_slice(),
            std::slice::from_ref(blocker)
        );
        assert_eq!(pair.owner_task(blocker), before);
    }
}

fn owner_pull_defers_an_active_pilot_and_admits_it_after_the_hold_ends() {
    let pair = Pair::new(2);
    let prepared = prepare(&pair, &pair.tasks[0]);
    let jobs = orbit_core::runtime::JobRuns::shared(
        pair.wire.owner.stored().sqlite_store().unwrap(),
        pair.wire.owner.base().workspace_id().unwrap(),
    );
    let run = jobs
        .insert_job_run("task_pilot_pipeline", 1, Utc::now(), None, None)
        .unwrap();
    jobs.mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
        .unwrap();
    let mut state = PipelineState::new(run.run_id.clone(), run.job_id, json!({}));
    state.record_step(0, JobRunState::Success, Some(prepared), None);
    orbit_core::app::run::write_run_state(pair.wire.owner.stored(), &run.run_id, &state).unwrap();

    let drain = pair.start_drain();
    let first_leaf = pair.running_leaf(&drain, 1);
    assert_eq!(pair.owner_status(&pair.tasks[0]), "backlog");
    assert!(pair.owner_has_claim_for_task(&pair.tasks[1]));
    let records = pair.follower_jobs.local_pull_admissions().unwrap();
    let receipt = records
        .iter()
        .filter_map(|record| record.receipt.as_ref())
        .find(|receipt| {
            receipt
                .claim
                .as_ref()
                .is_some_and(|claim| claim.task_id == pair.tasks[1])
        })
        .unwrap();
    assert_eq!(
        receipt.queue_depth, 0,
        "the remaining queue excludes the piloted task"
    );
    assert!(
        receipt.deferred_conflicts.iter().any(|entry| {
            entry.task_id == pair.tasks[0] && entry.reason.contains("active task-pilot preparation")
        }),
        "{receipt:?}"
    );

    jobs.finalize_job_run(&run.run_id, JobRunState::Success, Utc::now(), None)
        .unwrap();
    pair.leaf_fails_with(&first_leaf, "candidate validation failed");
    let second = pair.pass(&drain);
    assert!(launch_refused(&second), "{second}");
    assert!(
        pair.owner_claims()
            .iter()
            .any(|entry| entry["claim"]["task_id"] == pair.tasks[0])
    );
}

fn follower_claim_supersedes_a_prepared_assessment_without_unscoped_writes() {
    let pair = Pair::new(1);
    let prepared = prepare(&pair, &pair.tasks[0]);
    let drain = pair.start_drain();
    let leaf = pair.queued_leaf(&drain, 1);
    assert_eq!(pair.claimed_task(&leaf), pair.tasks[0]);
    let before = pair.owner_task(&pair.tasks[0]);
    let output = action(
        &pair,
        "apply_task_pilot_results",
        json!({
            "workspace_path": pair.owner_repo, "prepared": prepared,
            "results": [{"partition_index": 0, "task_ids": pair.tasks,
                "tasks": [{"task_id": pair.tasks[0], "context_files_before": ["file:src/f0.rs"]}]}],
        }),
    );
    assert_eq!(output["status"], "succeeded", "{output}");
    assert_eq!(output["outcome"], "superseded");
    assert_eq!(output["task_outcomes"][0]["reason"], "execution_claim");
    assert_eq!(output["applied_count"], 0);
    assert_eq!(output["unresolved_count"], 0);
    assert_eq!(pair.owner_task(&pair.tasks[0]), before);
    assert_eq!(
        action(&pair, "pipeline_success_guard", json!({"result": output}))["succeeded"],
        true
    );
}

/// A persisted owner pilot run for an apply to record failed repilots under.
/// It carries no prepare checkpoint, so it holds nothing out of the pull.
fn pilot_run(pair: &Pair) -> String {
    orbit_core::runtime::JobRuns::shared(
        pair.wire.owner.stored().sqlite_store().unwrap(),
        pair.wire.owner.base().workspace_id().unwrap(),
    )
    .insert_job_run("task_pilot_pipeline", 1, Utc::now(), None, None)
    .unwrap()
    .run_id
}

fn assert_no_unresolved_hold(pair: &Pair, task_id: &str) {
    assert!(
        task::get_task_history(pair.wire.owner.stored(), task_id)
            .unwrap()
            .iter()
            .all(|entry| entry.event != "task_pilot_unresolved"),
        "{task_id} is held by a claim, so apply records no hold"
    );
}

fn a_claimed_ci_sweep_task_fails_apply_without_aborting_the_report() {
    let pair = Pair::new(1);
    let task_id = &pair.tasks[0];
    task::update_task_as_human(
        &pair.wire.owner,
        task_id,
        task::TaskUpdateParams {
            tags: Some(vec![
                "ci-failure-sweep".into(),
                "ci-failure:fixture-key".into(),
            ]),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .unwrap();
    let mut input = assessment_input(&pair, "The repair is observable.", json!({}));
    input["ci_sweep_filing"] = json!({
        "task_id": task_id, "failure_key": "fixture-key", "tested_commit": "0123abcd",
        "workflow": "ci", "job": "test", "step": "cargo test",
        "run_urls": ["https://github.com/example/repo/actions/runs/1"],
    });
    input["promotion_authorized"] = json!(true);
    let drain = pair.start_drain();
    let leaf = pair.queued_leaf(&drain, 1);
    assert_eq!(&pair.claimed_task(&leaf), task_id);
    input["run_id"] = json!(pilot_run(&pair));
    let before = pair.owner_task(task_id);

    let output = action(&pair, "apply_task_pilot_results", input);

    assert_eq!(output["status"], "failed", "{output}");
    assert_eq!(
        output["task_outcomes"][0]["outcome"], "apply_failed",
        "{output}"
    );
    assert!(
        output["task_outcomes"][0]["error"]
            .as_str()
            .is_some_and(|error| error.contains("active execution claim")),
        "{output}"
    );
    assert_eq!(output["applied_count"], 0, "{output}");
    assert_eq!(output["unresolved_count"], 1, "{output}");
    assert_no_unresolved_hold(&pair, task_id);
    assert_eq!(pair.owner_task(task_id), before);
}

fn a_claimed_task_in_a_failed_partition_keeps_the_applied_siblings_report() {
    let pair = Pair::new(2);
    let prepared = action(
        &pair,
        "prepare_task_pilot",
        json!({
            "workspace_path": pair.owner_repo, "task_ids": pair.tasks, "base_branch": "main",
            "force_no_diff": true, "max_partition_size": 1,
        }),
    );
    let drain = pair.start_drain();
    let leaf = pair.queued_leaf(&drain, 1);
    let claimed = pair.claimed_task(&leaf);
    assert_eq!(claimed, pair.tasks[0]);
    let sibling = &pair.tasks[1];
    let results = prepared["partitions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|partition| {
            if partition["task_ids"] == json!([claimed]) {
                return Value::Null;
            }
            json!({
                "partition_index": partition["partition_index"], "task_ids": [sibling],
                "tasks": [{
                    "task_id": sibling, "context_files_before": ["file:src/f1.rs"],
                    "context_files_after": ["file:src/f1.rs"], "disposition": "selectors",
                    "recommended_crew": "fixture", "recommended_complexity": "low",
                    "confidence": "high",
                    "assessment_rationale": "The declared file contains the repair.",
                    "validation_approach": "Exercise the owner apply boundary.",
                    "evidence_gaps": [], "reassessment_triggers": [], "blocked_by": [],
                    "adr_conflicts": [], "utility_warnings": [], "surface_warnings": [],
                    "duplicate_of": null, "already_landed": null,
                }],
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(results.len(), 2, "{prepared}");
    let before = pair.owner_task(&claimed);

    let output = action(
        &pair,
        "apply_task_pilot_results",
        json!({
            "workspace_path": pair.owner_repo, "prepared": prepared,
            "run_id": pilot_run(&pair), "results": results,
        }),
    );

    assert_eq!(output["status"], "failed", "{output}");
    assert_eq!(output["applied_count"], 1, "{output}");
    assert_eq!(output["unresolved_count"], 1, "{output}");
    assert_eq!(output["failed_partitions"][0]["task_ids"], json!([claimed]));
    assert_eq!(
        output["failed_partitions"][0]["task_outcomes"][0]["outcome"], "invalid",
        "{output}"
    );
    assert_no_unresolved_hold(&pair, &claimed);
    assert_no_unresolved_hold(&pair, sibling);
    assert_eq!(pair.owner_task(&claimed), before);
}

#[test]
fn a_claimed_task_settling_before_unresolved_error_handling_keeps_the_report() {
    if !isolated(
        module_path!(),
        "a_claimed_task_settling_before_unresolved_error_handling_keeps_the_report",
    ) {
        return;
    }
    let pair = Pair::new(2);
    let prepared = action(
        &pair,
        "prepare_task_pilot",
        json!({
            "workspace_path": pair.owner_repo, "task_ids": pair.tasks, "base_branch": "main",
            "force_no_diff": true, "max_partition_size": 1,
        }),
    );
    let drain = pair.start_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let claimed = pair.claimed_task(&leaf);
    assert_eq!(claimed, pair.tasks[0]);
    let sibling = &pair.tasks[1];
    let results = prepared["partitions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|partition| {
            if partition["task_ids"] == json!([claimed]) {
                return Value::Null;
            }
            json!({
                "partition_index": partition["partition_index"], "task_ids": [sibling],
                "tasks": [{
                    "task_id": sibling, "context_files_before": ["file:src/f1.rs"],
                    "context_files_after": ["file:src/f1.rs"], "disposition": "selectors",
                    "recommended_crew": "fixture", "recommended_complexity": "low",
                    "confidence": "high",
                    "assessment_rationale": "The declared file contains the repair.",
                    "validation_approach": "Exercise the owner apply boundary.",
                    "evidence_gaps": [], "reassessment_triggers": [], "blocked_by": [],
                    "adr_conflicts": [], "utility_warnings": [], "surface_warnings": [],
                    "duplicate_of": null, "already_landed": null,
                }],
            })
        })
        .collect::<Vec<_>>();
    let run_id = pilot_run(&pair);
    let (refused_tx, refused_rx) = std::sync::mpsc::sync_channel(0);
    let (settled_tx, settled_rx) = std::sync::mpsc::sync_channel(0);
    let refused_task = claimed.clone();

    let (output, after_settle) = std::thread::scope(|scope| {
        let apply = scope.spawn(|| {
            orbit_core::test_support::with_unresolved_lock_error_hook(
                move |task_id, error| {
                    assert_eq!(task_id, refused_task);
                    assert_eq!(
                        error.claim_refusal(),
                        Some(orbit_common::ClaimRefusalKind::ActiveClaim),
                        "expected ActiveClaim refusal before settlement: {error}"
                    );
                    refused_tx.send(()).expect("notify claim refusal");
                    settled_rx.recv().expect("wait for claim settlement");
                },
                || {
                    action(
                        &pair,
                        "apply_task_pilot_results",
                        json!({
                            "workspace_path": pair.owner_repo, "prepared": prepared,
                            "run_id": run_id, "results": results,
                        }),
                    )
                },
            )
        });
        refused_rx.recv().expect("unresolved write lock refused");
        let settle = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            pair.leaf_fails_with(&leaf, "candidate validation failed");
            let settled = pair.pass_over(&drain, json!({"window_expired": true}));
            assert!(settled["error"].is_null(), "{settled}");
            assert!(
                !task::inspect_task_execution_claims(pair.wire.owner.stored(), &claimed)
                    .unwrap()
                    .iter()
                    .any(|inspection| inspection.claim.phase.protects_footprint()),
                "{claimed} claim must be settled before unresolved error handling"
            );
            pair.owner_task(&claimed)
        }));
        let _ = settled_tx.send(());
        drop(settled_tx);
        let apply_result = apply.join();
        let after_settle = match settle {
            Ok(snapshot) => snapshot,
            Err(panic) => std::panic::resume_unwind(panic),
        };
        (apply_result.expect("apply thread completes"), after_settle)
    });

    assert_eq!(output["status"], "failed", "{output}");
    assert_eq!(output["applied_count"], 1, "{output}");
    assert_eq!(output["unresolved_count"], 1, "{output}");
    assert_eq!(output["failed_partitions"][0]["task_ids"], json!([claimed]));
    assert_eq!(
        output["failed_partitions"][0]["task_outcomes"][0]["outcome"], "invalid",
        "{output}"
    );
    assert!(
        output["task_outcomes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|outcome| outcome["task_id"] == *sibling && outcome["outcome"] == "applied"),
        "{output}"
    );
    assert_no_unresolved_hold(&pair, &claimed);
    assert_no_unresolved_hold(&pair, sibling);
    assert_eq!(after_settle["status"], "blocked", "{after_settle}");
    assert_eq!(pair.owner_task(&claimed), after_settle);
}

#[test]
fn an_unrelated_error_before_unresolved_callback_keeps_its_original_error() {
    if !isolated(
        module_path!(),
        "an_unrelated_error_before_unresolved_callback_keeps_its_original_error",
    ) {
        return;
    }
    let pair = Pair::new(1);
    let task_id = &pair.tasks[0];
    let prepared = prepare(&pair, task_id);
    assert!(
        pair.wire
            .owner
            .stored()
            .stores()
            .tasks()
            .delete_task(task_id)
            .unwrap()
    );
    let run_id = pilot_run(&pair);
    let observed = std::sync::Arc::new(std::sync::Mutex::new(None));
    let observed_in_hook = std::sync::Arc::clone(&observed);

    let err = orbit_core::test_support::with_unresolved_lock_error_hook(
        move |failed_id, error| {
            *observed_in_hook.lock().unwrap() = Some((
                failed_id.to_string(),
                error.claim_refusal(),
                error.to_string(),
            ));
        },
        || {
            orbit_core::test_support::EngineHost::new(&pair.wire.owner)
                .run_deterministic(
                    "apply_task_pilot_results",
                    &json!({}),
                    &json!({
                        "workspace_path": pair.owner_repo, "prepared": prepared,
                        "run_id": run_id, "results": [Value::Null],
                    }),
                    ToolContext::default(),
                )
                .expect_err("unrelated failure before unresolved callback must propagate")
        },
    );

    let (failed_id, refusal, original) = observed
        .lock()
        .unwrap()
        .take()
        .expect("hook saw the pre-callback error");
    assert_eq!(failed_id, *task_id);
    assert_eq!(refusal, None, "{original}");
    assert!(
        err.to_string().contains(&original),
        "expected original error `{original}` in `{err}`"
    );
}

fn apply_validation_assessment(pair: &Pair, criterion: &str) {
    apply_assessment(pair, criterion, json!({}));
}

fn apply_validation_assessment_for_task(pair: &Pair, task_id: &str, criterion: &str) {
    apply_assessment_for_task(pair, task_id, criterion, json!({}));
}

fn owner_pull_holds_host_operational_until_a_decision_or_newer_assessment() {
    for release in ["approve-anyway", "selectors"] {
        let pair = Pair::new(2);
        let drain = pair.start_drain();
        let earlier_leaf = pair.running_leaf(&drain, 1);
        let earlier_receipt = pair
            .admission(&earlier_leaf)
            .receipt
            .expect("the earlier admission receipt");
        assert!(
            earlier_receipt.queue_depth > 0,
            "the stale earlier receipt must have queued work: {earlier_receipt:?}"
        );
        pair.leaf_hands_off(&earlier_leaf);

        let held_task = &pair.tasks[1];
        apply_assessment_for_task(
            &pair,
            held_task,
            "The owner-side repair is observable.",
            json!({
                "disposition": "host_operational", "context_files_after": [],
                "evidence": "Only the operator can repair the owner-side definition.",
            }),
        );
        task::update_task_as_human(
            &pair.wire.owner,
            held_task,
            task::TaskUpdateParams {
                tags: Some(vec!["no-pilot".into()]),
                ..Default::default()
            },
            "human:fixture".into(),
        )
        .unwrap();
        let first = pair.pass(&drain);
        assert!(first["error"].is_null(), "{first}");
        assert!(!pair.owner_has_claim_for_task(held_task));
        assert_eq!(pair.owner_status(held_task), "backlog");
        let records = pair.follower_jobs.local_pull_admissions().unwrap();
        let stale_first = records
            .iter()
            .find_map(|record| record.receipt.as_ref())
            .unwrap();
        assert_eq!(
            stale_first.request.request_id,
            earlier_receipt.request.request_id
        );
        assert!(stale_first.queue_depth > 0, "{stale_first:?}");
        let receipt = records
            .iter()
            .filter_map(|record| record.receipt.as_ref())
            .find(|receipt| {
                receipt.deferred_conflicts.iter().any(|entry| {
                    entry.task_id == *held_task
                        && entry.reason.contains("host_operational")
                        && entry
                            .reason
                            .contains("Only the operator can repair the owner-side definition.")
                })
            })
            .unwrap();
        assert_eq!(receipt.queue_depth, 0);

        let history = task::get_task_history(pair.wire.owner.stored(), held_task).unwrap();
        let hold = history
            .iter()
            .find(|entry| entry.event == "host_operational_held")
            .unwrap();
        let record: Value = serde_json::from_str(hold.note.as_deref().unwrap()).unwrap();
        assert_eq!(record["disposition"], "host_operational");
        if release == "selectors" {
            apply_assessment_for_task(
                &pair,
                held_task,
                "The owner-side repair is observable.",
                json!({}),
            );
        } else {
            task::update_task_as_human(&pair.wire.owner, held_task, task::TaskUpdateParams {
                comment: Some("task-pilot-admission: approve-anyway\nThe operator reviewed the handoff and accepts admission.".into()),
                ..Default::default()
            }, "human:fixture".into()).unwrap();
        }
        let second = pair.pass(&drain);
        assert!(launch_refused(&second), "{second}");
        assert!(pair.owner_has_claim_for_task(held_task));
    }
}

fn owner_pull_admits_selectors_and_verified_no_diff_dispositions() {
    for disposition in ["selectors", "verified_no_diff"] {
        let pair = Pair::new(1);
        let findings = if disposition == "verified_no_diff" {
            json!({"disposition": disposition, "context_files_after": [], "evidence": "The operator verified that no repository edit is needed."})
        } else {
            json!({})
        };
        apply_assessment(&pair, "The repair is observable.", findings);
        let drain = pair.start_drain();
        let first = pair.pass(&drain);
        assert!(launch_refused(&first), "{first}");
        assert!(pair.owner_has_claim_for_task(&pair.tasks[0]));
    }
}

fn owner_pull_holds_edited_requirements_until_an_explicit_new_assessment() {
    let pair = Pair::new(1);
    let task = &pair.tasks[0];
    apply_assessment(&pair, "The original repair is observable.", json!({}));
    task::update_task_as_human(
        &pair.wire.owner,
        task,
        task::TaskUpdateParams {
            acceptance_criteria: Some(vec!["The revised repair is observable.".into()]),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .unwrap();
    let drain = pair.start_drain();
    let held = pair.pass(&drain);
    assert!(held["error"].is_null(), "{held}");
    assert!(!pair.owner_has_claim_for_task(task));
    let (reason, detail) = recorded_wait(&pair, &drain, task);
    assert_eq!(reason, "owner_hold");
    assert!(detail.contains("orbit task repilot"), "{detail}");
    apply_assessment(&pair, "The revised repair is observable.", json!({}));
    let released = pair.pass(&drain);
    assert!(launch_refused(&released), "{released}");
    assert!(pair.owner_has_claim_for_task(task));
}

/// [ORB-21238] An operator's `no-pilot` skip releases the stale hold at owner
/// pull admission without a new assessment.
fn owner_pull_admits_edited_requirements_an_operator_skipped_the_pilot_for() {
    let pair = Pair::new(1);
    let task = &pair.tasks[0];
    apply_assessment(&pair, "The original repair is observable.", json!({}));
    task::update_task_as_human(
        &pair.wire.owner,
        task,
        task::TaskUpdateParams {
            acceptance_criteria: Some(vec!["The revised repair is observable.".into()]),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .unwrap();
    let drain = pair.start_drain();
    let held = pair.pass(&drain);
    assert!(held["error"].is_null(), "{held}");
    assert!(!pair.owner_has_claim_for_task(task));
    let (_, detail) = recorded_wait(&pair, &drain, task);
    assert!(detail.contains("no-pilot"), "{detail}");
    let mut tags = task::get_task(pair.wire.owner.stored(), task).unwrap().tags;
    tags.push("no-pilot".into());
    task::update_task_as_human(
        &pair.wire.owner,
        task,
        task::TaskUpdateParams {
            tags: Some(tags),
            ..Default::default()
        },
        "human:operator".into(),
    )
    .unwrap();
    let released = pair.pass(&drain);
    assert!(launch_refused(&released), "{released}");
    assert!(pair.owner_has_claim_for_task(task));
}

/// Re-scope the task to `criterion` and apply one assessment of it carrying
/// the agent findings in `findings`.
pub(super) fn apply_assessment(pair: &Pair, criterion: &str, findings: Value) {
    apply_assessment_for_task(pair, &pair.tasks[0], criterion, findings);
}

fn apply_assessment_for_task(pair: &Pair, task_id: &str, criterion: &str, findings: Value) {
    let input = assessment_input_for_task(pair, task_id, criterion, findings);
    let output = action(pair, "apply_task_pilot_results", input);
    assert_eq!(output["status"], "succeeded", "{output}");
    assert_eq!(output["applied_count"], 1, "{output}");
}

fn assessment_input(pair: &Pair, criterion: &str, findings: Value) -> Value {
    assessment_input_for_task(pair, &pair.tasks[0], criterion, findings)
}

fn assessment_input_for_task(
    pair: &Pair,
    task_id: &str,
    criterion: &str,
    findings: Value,
) -> Value {
    let context_file = format!(
        "file:src/f{}.rs",
        pair.tasks
            .iter()
            .position(|id| id == task_id)
            .expect("assessment task belongs to the pair")
    );
    task::update_task_as_human(
        &pair.wire.owner,
        task_id,
        task::TaskUpdateParams {
            acceptance_criteria: Some(vec![criterion.into()]),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .unwrap();
    let prepared = prepare(pair, task_id);
    let mut assessment = json!({
        "task_id": task_id, "context_files_before": [context_file],
        "context_files_after": [context_file], "disposition": "selectors",
        "recommended_crew": "fixture", "recommended_complexity": "low",
        "confidence": "high", "assessment_rationale": "The declared file contains the repair.",
        "validation_approach": "Exercise the owner admission boundary.",
        "evidence_gaps": [], "reassessment_triggers": [], "blocked_by": [],
        "adr_conflicts": [], "utility_warnings": [], "surface_warnings": [],
        "duplicate_of": null, "already_landed": null,
    });
    for (field, finding) in findings.as_object().unwrap() {
        assessment[field] = finding.clone();
    }
    json!({
        "workspace_path": pair.owner_repo, "prepared": prepared,
        "results": [{"partition_index": 0, "task_ids": [task_id], "tasks": [assessment]}],
    })
}

fn owner_pull_holds_operator_validation_until_the_operator_resolves_it() {
    for decision in ["evaluated", "approve-anyway", "rescope"] {
        let pair = Pair::new(2);
        let drain = pair.start_drain();
        let earlier_leaf = pair.running_leaf(&drain, 1);
        let earlier_receipt = pair
            .admission(&earlier_leaf)
            .receipt
            .expect("the earlier admission receipt");
        assert!(
            earlier_receipt.queue_depth > 0,
            "the stale earlier receipt must have queued work: {earlier_receipt:?}"
        );
        pair.leaf_hands_off(&earlier_leaf);

        let held_task = &pair.tasks[1];
        apply_validation_assessment_for_task(
            &pair,
            held_task,
            "Run a live evaluation with `orbit.pipeline.invoke`.",
        );
        let history = task::get_task_history(pair.wire.owner.stored(), held_task).unwrap();
        assert!(history.iter().any(|entry| entry.from_status
            == Some(orbit_types::task::TaskStatus::Proposed)
            && entry.to_status == Some(orbit_types::task::TaskStatus::Backlog)
            && entry.by == "human:fixture"));
        let hold = history
            .iter()
            .find(|entry| entry.event == "operator_validation_held")
            .unwrap();
        let evidence: Value = serde_json::from_str(hold.note.as_deref().unwrap()).unwrap();
        assert_eq!(evidence["hold"]["requirements"][0]["criterion"], 1);
        assert_eq!(
            evidence["hold"]["requirements"][0]["tool"],
            "orbit.pipeline.invoke"
        );
        let first = pair.pass(&drain);
        assert!(first["error"].is_null(), "{first}");
        assert!(!pair.owner_has_claim_for_task(held_task));
        assert_eq!(pair.owner_status(held_task), "backlog");
        let records = pair.follower_jobs.local_pull_admissions().unwrap();
        let stale_first = records
            .iter()
            .find_map(|record| record.receipt.as_ref())
            .unwrap();
        assert_eq!(
            stale_first.request.request_id,
            earlier_receipt.request.request_id
        );
        assert!(stale_first.queue_depth > 0, "{stale_first:?}");
        let receipt = records
            .iter()
            .filter_map(|record| record.receipt.as_ref())
            .find(|receipt| {
                receipt.deferred_conflicts.iter().any(|entry| {
                    entry.task_id == *held_task
                        && entry
                            .reason
                            .contains("criterion 1 requires `orbit.pipeline.invoke`")
                })
            })
            .unwrap();
        assert_eq!(receipt.queue_depth, 0);

        let mut resolution = orbit_core::app::task::TaskUpdateParams::default();
        if decision == "rescope" {
            resolution.acceptance_criteria = Some(vec![
                "Observe the repair through the runtime fixture.".into(),
            ]);
        } else {
            resolution.comment = Some(format!(
                "task-pilot-admission: {decision}\nThe operator completed the required evaluation and attached operator-evaluation.json."
            ));
        }
        if decision == "evaluated" {
            resolution.upsert_artifacts = vec![TaskArtifact::from_text(
                "operator-evaluation.json",
                json!({"criterion": 1, "tool": "orbit.pipeline.invoke", "outcome": "passed"})
                    .to_string(),
            )];
        }
        task::update_task_as_human(
            &pair.wire.owner,
            held_task,
            resolution,
            "human:fixture".into(),
        )
        .unwrap();
        if decision == "rescope" {
            let held = pair.pass(&drain);
            assert!(held["error"].is_null(), "{held}");
            assert!(!pair.owner_has_claim_for_task(held_task));
            assert_eq!(recorded_wait(&pair, &drain, held_task).0, "owner_hold");
            apply_assessment_for_task(
                &pair,
                held_task,
                "Observe the repair through the runtime fixture.",
                json!({}),
            );
        }
        let second = pair.pass(&drain);
        assert!(launch_refused(&second), "{second}");
        assert!(pair.owner_has_claim_for_task(held_task));
    }
}

/// What the follower's drain recorded of the owner's idle answer for `task`:
/// its reason code and the owner's sentence [ORB-15278].
fn recorded_wait(pair: &Pair, drain: &str, task: &str) -> (String, String) {
    let recorded = orbit_core::app::run::read_run_state(pair.follower.stored(), drain)
        .unwrap()
        .unwrap()
        .pull_drain
        .drain_last_pass
        .expect("the pass is recorded");
    recorded
        .deferred
        .iter()
        .chain(&recorded.excluded)
        .find(|waiting| waiting.task_id == task)
        .map(|waiting| {
            (
                waiting.reason.clone().unwrap_or_default(),
                waiting.detail.clone().unwrap_or_default(),
            )
        })
        .unwrap_or_else(|| panic!("{task} is not recorded as waiting: {recorded:#?}"))
}

fn a_native_os_finding_tags_the_task_so_a_follower_of_another_os_does_not_claim_it() {
    let mut pair = Pair::new(1);
    apply_assessment(
        &pair,
        "A real macOS `sandbox-exec` launch of the fixture succeeds.",
        json!({"required_os": [{
            "criterion": 1, "os": "macos",
            "evidence": "The criterion requires a native macOS sandbox-exec launch.",
        }]}),
    );
    // The untagged task now routes by the tag the pilot added.
    let task = task::get_task(pair.wire.owner.stored(), &pair.tasks[0]).unwrap();
    assert!(
        task.tags.contains(&"os:macos".to_string()),
        "{:?}",
        task.tags
    );
    pair.follower = orbit_core::runtime::with_host_os(
        pair.follower.clone(),
        Some(orbit_types::task::HostOs::Linux),
    );
    let drain = pair.start_drain();
    let first = pair.pass(&drain);
    assert!(first["error"].is_null(), "{first}");
    assert!(pair.owner_claims().is_empty());
    assert_eq!(pair.owner_status(&pair.tasks[0]), "backlog");
    let (reason, detail) = recorded_wait(&pair, &drain, &pair.tasks[0]);
    assert_eq!(reason, "host_os_mismatch", "{detail}");
    assert!(detail.contains("os:macos"), "{detail}");

    // A follower that can produce the evidence is handed the task.
    pair.follower = orbit_core::runtime::with_host_os(
        pair.follower.clone(),
        Some(orbit_types::task::HostOs::Macos),
    );
    let mac_drain = pair.start_drain();
    pair.pass(&mac_drain);
    assert!(pair.owner_has_claim_for_task(&pair.tasks[0]));
}

fn a_machine_finding_keeps_the_task_off_every_other_machine() {
    let pair = Pair::new(1);
    let criterion =
        "Timings measured on the owner against its live task store reach a p95 under 1 s.";
    apply_assessment(
        &pair,
        criterion,
        json!({"required_machine": [{
            "criterion": 1, "machine": OWNER,
            "evidence": "Only the owner's live store holds the measured workspace.",
        }]}),
    );
    // A machine requirement has no tag: routing is the owner's hold alone.
    let task = task::get_task(pair.wire.owner.stored(), &pair.tasks[0]).unwrap();
    assert!(
        !task.tags.iter().any(|tag| tag.starts_with("os:")),
        "{:?}",
        task.tags
    );
    let drain = pair.start_drain();
    let first = pair.pass(&drain);
    assert!(first["error"].is_null(), "{first}");
    assert!(pair.owner_claims().is_empty());
    assert_eq!(pair.owner_status(&pair.tasks[0]), "backlog");
    let (reason, detail) = recorded_wait(&pair, &drain, &pair.tasks[0]);
    assert_eq!(reason, "owner_hold", "{detail}");
    assert!(
        detail.starts_with("Machine requirement: criterion 1")
            && detail.contains(&format!("only machine {OWNER}"))
            && detail.contains(&format!("machine {FOLLOWER} cannot satisfy it")),
        "{detail}"
    );

    // Re-scoping the criterion releases the hold.
    task::update_task_as_human(
        &pair.wire.owner,
        &pair.tasks[0],
        task::TaskUpdateParams {
            acceptance_criteria: Some(vec![
                "The freshness statement's query plan searches tags by task id.".into(),
            ]),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .unwrap();
    let held = pair.pass(&drain);
    assert!(held["error"].is_null(), "{held}");
    assert!(!pair.owner_has_claim_for_task(&pair.tasks[0]));
    apply_assessment(
        &pair,
        "The freshness statement's query plan searches tags by task id.",
        json!({}),
    );
    pair.pass(&drain);
    assert!(pair.owner_has_claim_for_task(&pair.tasks[0]));
}

#[test]
fn owner_pull_requires_fresh_criteria_and_ignores_advisory_transport_findings() {
    if !isolated(
        module_path!(),
        "owner_pull_requires_fresh_criteria_and_ignores_advisory_transport_findings",
    ) {
        return;
    }
    for criterion in [
        "Call `proc.spawn` over MCP to validate the fixture.",
        "Read the fixture through `orbit.task.eligible`.",
        "An agent calling `orbit.pipeline.invoke` receives the expected denial.",
        "Run the current scenario with `orbit.pipeline.invoke`.",
    ] {
        let pair = Pair::new(1);
        apply_validation_assessment(&pair, criterion);
        if criterion.starts_with("Run") {
            task::update_task_as_human(
                &pair.wire.owner,
                &pair.tasks[0],
                task::TaskUpdateParams {
                    acceptance_criteria: Some(vec![
                        "Observe the revised repair through the runtime fixture.".into(),
                    ]),
                    ..Default::default()
                },
                "human:fixture".into(),
            )
            .unwrap();
            apply_validation_assessment(
                &pair,
                "Observe the revised repair through the runtime fixture.",
            );
        }
        let drain = pair.start_drain();
        let pass = pair.pass(&drain);
        assert!(launch_refused(&pass), "{pass}");
        assert!(pair.owner_has_claim_for_task(&pair.tasks[0]));
    }
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    pilot_can_record_a_claimed_prerequisite_without_mutating_it_scenarios,
    pilot_can_record_a_claimed_prerequisite_without_mutating_it,
    owner_pull_defers_an_active_pilot_and_admits_it_after_the_hold_ends,
    follower_claim_supersedes_a_prepared_assessment_without_unscoped_writes,
    a_claimed_ci_sweep_task_fails_apply_without_aborting_the_report,
    a_claimed_task_in_a_failed_partition_keeps_the_applied_siblings_report,
    owner_pull_holds_host_operational_until_a_decision_or_newer_assessment,
    owner_pull_admits_selectors_and_verified_no_diff_dispositions,
    owner_pull_holds_edited_requirements_until_an_explicit_new_assessment,
    owner_pull_admits_edited_requirements_an_operator_skipped_the_pilot_for,
    owner_pull_holds_operator_validation_until_the_operator_resolves_it,
    a_native_os_finding_tags_the_task_so_a_follower_of_another_os_does_not_claim_it,
    a_machine_finding_keeps_the_task_off_every_other_machine
);
