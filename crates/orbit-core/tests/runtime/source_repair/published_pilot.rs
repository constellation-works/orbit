//! Kept deliveries stay off automatic feasibility-only re-pilots and stale
//! feasibility holds while preserving every independent pilot and publication
//! guard.

use orbit_core::app::automation::evaluate_routine;
use orbit_core::app::task::{self, TaskAddParams, TaskUpdateParams};
use orbit_core::unit::workspace_auto::workspace_auto_readiness;
use orbit_engine::{Dispatch, RunLifecycle};
use orbit_store::contract::TaskHistoryUpdateParams;
use orbit_types::task::{
    CANDIDATE_DISCARDED_EVENT, Task, TaskComment, TaskComplexity, TaskDecision, TaskHistoryEntry,
    TaskStatus,
};
use orbit_types::workflow::RoutineDefinition;
use serde_json::{Value, json};

use super::failed_publication::drained_handoff_fixture;
use super::handoff_requeue::{assert_next_run_resumes_the_published_candidate, requeue};
use super::published_owner::{
    adopt, assert_readiness_ready, commit_push_and_reuse_pr, get_task, host, next,
    published_requeue,
};
use super::*;

const OLD_FEASIBILITY_DIGEST: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

fn update_history(f: &Fixture, task_id: &str, params: TaskHistoryUpdateParams) {
    let registry = orbit_store::maintenance::task_registry::TaskRegistryStore::open(
        &orbit_store::maintenance::task_registry::task_registry_path(
            &f.runtime.base().global_root(),
        ),
    )
    .unwrap();
    orbit_store::CoordinatedWorkspaceBackends::workspace_coordinated_backends(
        registry,
        f.runtime.base().workspace_id().unwrap(),
        f.runtime.stored().sqlite_store().unwrap(),
    )
    .unwrap()
    .task
    .history
    .update_task_history(task_id, params)
    .unwrap();
}

fn requirements_digest(task: &Task) -> String {
    orbit_common::security::release::sha256_hex(
        json!([task.description.trim(), task.acceptance_criteria])
            .to_string()
            .as_bytes(),
    )
}

fn criteria_digest(task: &Task) -> String {
    orbit_common::security::release::sha256_hex(
        json!(task.acceptance_criteria).to_string().as_bytes(),
    )
}

/// Seed an applied task-pilot receipt made under older feasibility rules.
fn seed_old_feasibility_pilot(f: &Fixture, task_id: &str, extra_audit: Value, op_id: &str) {
    assert_ne!(
        OLD_FEASIBILITY_DIGEST,
        orbit_core::test_support::pilot_feasibility_rules_digest(),
        "test fixture digest must differ from current shipped feasibility rules"
    );
    let task = get_task(f, task_id);
    let mut audit = json!({
        "assessment": {
            "disposition": "selectors",
            "context_files_after": ["file:source.txt"],
            "utility_warnings": [],
            "duplicate_of": null,
            "already_landed": null,
        },
        "pilot_feasibility_rules": OLD_FEASIBILITY_DIGEST,
        "assessed_requirements": requirements_digest(&task),
    });
    if let Some(extra) = extra_audit.as_object() {
        for (key, value) in extra {
            if key == "assessment"
                && let Some(fields) = value.as_object()
            {
                for (field, field_value) in fields {
                    audit["assessment"][field] = field_value.clone();
                }
            } else {
                audit[key] = value.clone();
            }
        }
    }
    let at = Utc::now();
    update_history(
        f,
        task_id,
        TaskHistoryUpdateParams {
            actor: "task-pilot".into(),
            append_comments: vec![TaskComment {
                actor: None,
                at,
                by: "task-pilot".into(),
                message: format!("operation_id={op_id}\n{audit}"),
                operation_id: None,
            }],
            append_history: vec![TaskHistoryEntry {
                actor: None,
                at,
                by: "task-pilot".into(),
                event: "task_pilot_applied".into(),
                note: Some(format!("selectors (operation_id={op_id})")),
                from_status: None,
                to_status: None,
                operation_id: Some(op_id.into()),
                decision: None,
                surface: None,
                caller: None,
            }],
            ..Default::default()
        },
    );
}

fn pilot_routine() -> RoutineDefinition {
    serde_json::from_value(json!({
        "schemaVersion": 1,
        "name": "fixture-pilot",
        "enabled": true,
        "target": "job:task_pilot_pipeline",
        "trigger": {
            "state": {
                "kind": "preparation_eligible",
                "owner_machine": "hm_fixture",
                "branch": "main",
                "debounce_minutes": 2,
                "max_wait_minutes": 10,
                "max_items": 50,
                "retries": 1,
                "deadline_minutes": 90,
            }
        }
    }))
    .unwrap()
}

fn auto_prepare_pilot(f: &Fixture) -> Value {
    host(f)
        .run_deterministic(
            "prepare_task_pilot",
            &json!({}),
            &json!({"workspace_path": f.repo, "base_branch": "main"}),
            Default::default(),
        )
        .unwrap()
}

fn explicit_prepare_pilot(f: &Fixture, task_id: &str) -> Value {
    host(f)
        .run_deterministic(
            "prepare_task_pilot",
            &json!({}),
            &json!({
                "workspace_path": f.repo,
                "base_branch": "main",
                "task_ids": [task_id],
            }),
            Default::default(),
        )
        .unwrap()
}

fn apply_clean_pilot(f: &Fixture, task_id: &str, prepared: &Value) -> Value {
    let current = get_task(f, task_id);
    let revision = prepared["source"]["source_revision"].as_str().unwrap();
    let tree = git(&f.repo, &["rev-parse", &format!("{revision}^{{tree}}")]);
    host(f)
        .run_deterministic(
            "apply_task_pilot_results",
            &json!({}),
            &json!({
                "workspace_path": f.repo,
                "prepared": prepared,
                "results": [{
                    "partition_index": 0,
                    "task_ids": [task_id],
                    "observed_revision": revision,
                    "observed_tree": tree,
                    "tasks": [{
                        "task_id": task_id,
                        "context_files_before": current.context_files,
                        "context_files_after": ["file:source.txt"],
                        "disposition": "selectors",
                        "recommended_crew": "fixture",
                        "recommended_complexity": "medium",
                        "confidence": "high",
                        "assessment_rationale": "source.txt contains the change.",
                        "validation_approach": "Exercise admission and adoption.",
                        "evidence_gaps": [],
                        "reassessment_triggers": [],
                        "blocked_by": [],
                        "adr_conflicts": [],
                        "utility_warnings": [],
                        "surface_warnings": [],
                        "duplicate_of": null,
                        "already_landed": null,
                    }],
                }],
            }),
            Default::default(),
        )
        .unwrap()
}

fn assert_held(f: &Fixture, task_id: &str, expected_reason: &str, check_workflow_refusal: bool) {
    let listed = host(f)
        .run_deterministic(
            "list_backlog_tasks",
            &json!({}),
            &json!({}),
            Default::default(),
        )
        .unwrap();
    assert!(
        !listed["task_ids"]
            .as_array()
            .unwrap()
            .iter()
            .any(|id| id == task_id),
        "expected {task_id} excluded from list_backlog_tasks: {listed}"
    );
    let exclusion = listed["excluded"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == task_id)
        .unwrap_or_else(|| panic!("expected exclusion for {task_id}: {listed}"));
    assert_eq!(exclusion["reason"], expected_reason, "{listed}");

    let wave = host(f)
        .run_deterministic(
            "classify_workspace_auto_tasks",
            &json!({}),
            &json!({"max_active_leaf_runs": 2}),
            Default::default(),
        )
        .unwrap();
    assert!(
        !wave["loose_task_ids"]
            .as_array()
            .unwrap()
            .iter()
            .any(|id| id == task_id),
        "expected {task_id} excluded from wave: {wave}"
    );

    let readiness = workspace_auto_readiness(&f.runtime, &[], None, 50, &[]).unwrap();
    let row = readiness["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["task_id"] == task_id)
        .unwrap_or_else(|| panic!("expected readiness entry for {task_id}: {readiness}"));
    assert_eq!(row["eligible"], false, "{row}");
    assert_eq!(row["reason"], expected_reason, "{row}");

    if check_workflow_refusal {
        let err = RunLifecycle::admit_task_for_workflow(&host(f), task_id, "worktree_setup")
            .expect_err("workflow admission must refuse held task")
            .to_string();
        assert!(!err.is_empty());
    }
}

fn assert_auto_pilot_selected(f: &Fixture, task_id: &str, expected: bool) {
    let prepared = auto_prepare_pilot(f);
    let selected = prepared["task_ids"]
        .as_array()
        .unwrap()
        .iter()
        .any(|id| id == task_id);
    assert_eq!(
        selected, expected,
        "automatic prepare_task_pilot selection for {task_id}: {prepared}"
    );
}

fn assert_routine_pending(f: &Fixture, task_id: &str, expected: bool) {
    let evaluated = evaluate_routine(&f.runtime, &pilot_routine(), true, Utc::now()).unwrap();
    let members = evaluated.state.unwrap().members.unwrap();
    let pending = members
        .pending
        .values()
        .any(|member| member.task_ids.iter().any(|id| id == task_id));
    assert_eq!(
        pending, expected,
        "PreparationEligible routine pending state for {task_id}: {:?}",
        members.pending
    );
}

/// AC 1 & AC 2: a backlog task with a kept publication and an older
/// feasibility-rules assessment is skipped by automatic pilots, keeps its
/// selectors and crew, passes dispatch admission, and adopts its kept PR; the
/// same task without a kept publication is still selected and piloted again,
/// and an explicit operator re-pilot of a kept publication still runs.
pub(super) fn stale_feasibility_rules_keep_pilots_off_kept_deliveries_and_adopt_pr() {
    let (f, _) = published_requeue(true);
    seed_old_feasibility_pilot(&f, &f.task, json!({}), &"1".repeat(64));
    let before = get_task(&f, &f.task);

    // Automatic discovery and state-triggered routine both leave it alone.
    assert_auto_pilot_selected(&f, &f.task, false);
    assert_routine_pending(&f, &f.task, false);

    // Selectors and crew stay untouched.
    let after_pilot_checks = get_task(&f, &f.task);
    assert_eq!(after_pilot_checks.context_files, before.context_files);
    assert_eq!(after_pilot_checks.crew, before.crew);
    assert_eq!(after_pilot_checks.crew_source, before.crew_source);

    // Backlog admission, wave classification, readiness and workflow admission
    // all accept the task despite older feasibility rules.
    let listed = host(&f)
        .run_deterministic(
            "list_backlog_tasks",
            &json!({}),
            &json!({}),
            Default::default(),
        )
        .unwrap();
    assert_eq!(listed["task_ids"], json!([f.task]), "{listed}");
    let wave = host(&f)
        .run_deterministic(
            "classify_workspace_auto_tasks",
            &json!({}),
            &json!({"max_active_leaf_runs": 2}),
            Default::default(),
        )
        .unwrap();
    assert_eq!(wave["loose_task_ids"], json!([f.task]), "{wave}");
    assert_readiness_ready(&f);

    let admitted =
        RunLifecycle::admit_task_for_workflow(&host(&f), &f.task, "worktree_setup").unwrap();
    assert_eq!(admitted.status, TaskStatus::InProgress);

    // Move back to backlog and confirm the next run adopts and reuses the kept PR.
    super::published_owner::set_status(&f, &f.task, TaskStatus::Backlog);
    let (run, setup) = next(&f);
    adopt(&f, &run.run_id, &setup, false, "resumed_carried", true);
    commit_push_and_reuse_pr(&f, &run.run_id, &setup, false);
    drop(f);

    // AC 2 (part a): the same backlog task without a kept publication is still
    // held by stale feasibility rules, selected by automatic pilots, and
    // cleared once piloted again.
    let (f_plain, _) = published_requeue(true);
    let plain = task::add_task(
        &f_plain.runtime,
        TaskAddParams {
            title: "Plain backlog work".into(),
            description: "Repair remaining compiler error".into(),
            acceptance_criteria: vec!["Continue the same PR".into()],
            plan: "Repair the observed failure".into(),
            status: Some(TaskStatus::Backlog),
            context_files: vec!["file:source.txt".into()],
            complexity: TaskComplexity::Medium,
            ..Default::default()
        },
    )
    .unwrap();
    seed_old_feasibility_pilot(&f_plain, &plain.id, json!({}), &"2".repeat(64));

    assert_held(&f_plain, &plain.id, "pilot_assessment_stale", true);
    assert_auto_pilot_selected(&f_plain, &plain.id, true);
    assert_routine_pending(&f_plain, &plain.id, true);

    let prepared = auto_prepare_pilot(&f_plain);
    assert_eq!(prepared["task_ids"], json!([plain.id]), "{prepared}");
    let applied = apply_clean_pilot(&f_plain, &plain.id, &prepared);
    assert_eq!(applied["status"], "succeeded", "{applied}");
    assert_eq!(applied["applied_count"], 1, "{applied}");
    assert_eq!(
        RunLifecycle::admit_task_for_workflow(&host(&f_plain), &plain.id, "worktree_setup")
            .unwrap()
            .status,
        TaskStatus::InProgress
    );
    drop(f_plain);

    // AC 2 (part b): an explicit operator re-pilot of a task with a kept
    // publication still runs and applies a fresh assessment.
    let (f_explicit, _) = published_requeue(true);
    seed_old_feasibility_pilot(&f_explicit, &f_explicit.task, json!({}), &"3".repeat(64));
    let explicit = explicit_prepare_pilot(&f_explicit, &f_explicit.task);
    assert_eq!(explicit["task_ids"], json!([f_explicit.task]), "{explicit}");
    assert_eq!(
        explicit["tasks"][0]["pilot_mode_reason"], "feasibility_rules_changed",
        "{explicit}"
    );
    let applied = apply_clean_pilot(&f_explicit, &f_explicit.task, &explicit);
    assert_eq!(applied["status"], "succeeded", "{applied}");
    assert_eq!(applied["applied_count"], 1, "{applied}");
}

/// AC 3: every independent pilot finding, requirement change, unresolved
/// failed pilot, native-OS hold, discarded candidate, un-undone digest edit,
/// and unreadable publication record still holds or refuses.
pub(super) fn kept_delivery_still_holds_or_refuses_every_independent_pilot_and_publication_guard() {
    // 1. Latest assessment holds a finding (duplicate_of, footprint_unresolved, host_operational).
    {
        let (f, _) = published_requeue(true);
        seed_old_feasibility_pilot(
            &f,
            &f.task,
            json!({
                "assessment": {
                    "duplicate_of": {
                        "task_id": f.task,
                        "evidence": "Covered by existing work.",
                    }
                }
            }),
            &"a".repeat(64),
        );
        assert_held(&f, &f.task, "pilot_duplicate", false);
    }
    {
        let (f, _) = published_requeue(true);
        seed_old_feasibility_pilot(
            &f,
            &f.task,
            json!({
                "assessment": {
                    "utility_warnings": [{
                        "hold": "footprint_unresolved",
                        "holds_promotion": true,
                        "text": "Could not establish the lock footprint.",
                    }]
                }
            }),
            &"b".repeat(64),
        );
        assert_held(&f, &f.task, "pilot_footprint_unresolved", false);
    }
    {
        let (f, _) = published_requeue(true);
        seed_old_feasibility_pilot(
            &f,
            &f.task,
            json!({
                "assessment": {
                    "disposition": "host_operational",
                    "evidence": "Requires owner-side repair.",
                }
            }),
            &"c".repeat(64),
        );
        assert_held(&f, &f.task, "host_operational_handoff", true);
    }

    // 2. Description or acceptance criteria changed after the assessment.
    for edit_criteria in [false, true] {
        let (f, _) = published_requeue(true);
        seed_old_feasibility_pilot(&f, &f.task, json!({}), &"d".repeat(64));
        task::update_task_as_human(
            &f.runtime,
            &f.task,
            if edit_criteria {
                TaskUpdateParams {
                    acceptance_criteria: Some(vec!["Changed acceptance criterion.".into()]),
                    ..Default::default()
                }
            } else {
                TaskUpdateParams {
                    description: Some("Changed description after pilot.".into()),
                    ..Default::default()
                }
            },
            "human:fixture".into(),
        )
        .unwrap();
        assert_held(&f, &f.task, "pilot_assessment_stale", true);
        let err = RunLifecycle::admit_task_for_workflow(&host(&f), &f.task, "worktree_setup")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("description or acceptance criteria changed"),
            "{err}"
        );
        assert_auto_pilot_selected(&f, &f.task, true);
        assert_routine_pending(&f, &f.task, true);
    }

    // 3. Unresolved failed pilot after the latest applied assessment.
    {
        let (f, _) = published_requeue(true);
        seed_old_feasibility_pilot(&f, &f.task, json!({}), &"e".repeat(64));
        update_history(
            &f,
            &f.task,
            TaskHistoryUpdateParams {
                actor: "system".into(),
                append_history: vec![TaskHistoryEntry {
                    actor: None,
                    at: Utc::now() + chrono::Duration::seconds(1),
                    by: "system".into(),
                    event: "task_pilot_unresolved".into(),
                    note: Some(json!({"pilot_run_id": "jrun-failed-pilot"}).to_string()),
                    from_status: None,
                    to_status: None,
                    operation_id: None,
                    decision: Some(TaskDecision::PilotUnresolved {
                        pilot_run_id: "jrun-failed-pilot".into(),
                    }),
                    surface: None,
                    caller: None,
                }],
                ..Default::default()
            },
        );
        assert_held(&f, &f.task, "pilot_assessment_stale", true);
        assert_auto_pilot_selected(&f, &f.task, false);
    }

    // 4. Native-OS hold still surfaces once stale feasibility rules no longer shadow it.
    {
        let (f, _) = published_requeue(true);
        let current = get_task(&f, &f.task);
        let other_os = if cfg!(target_os = "macos") {
            "linux"
        } else {
            "macos"
        };
        seed_old_feasibility_pilot(
            &f,
            &f.task,
            json!({
                "native_os_hold": {
                    "criteria": criteria_digest(&current),
                    "requirements": [{"criterion": 1, "os": other_os}],
                }
            }),
            &"f".repeat(64),
        );
        assert_held(&f, &f.task, "native_os_required", true);
        let err = RunLifecycle::admit_task_for_workflow(&host(&f), &f.task, "worktree_setup")
            .unwrap_err()
            .to_string();
        assert!(err.contains("Native OS requirement"), "{err}");
    }

    // 5. Kept publication whose candidate was discarded.
    {
        let (f, _) = published_requeue(true);
        seed_old_feasibility_pilot(&f, &f.task, json!({}), &"4".repeat(64));
        update_history(
            &f,
            &f.task,
            TaskHistoryUpdateParams {
                actor: "human:fixture".into(),
                append_history: vec![TaskHistoryEntry {
                    actor: None,
                    at: Utc::now() + chrono::Duration::seconds(1),
                    by: "human:fixture".into(),
                    event: CANDIDATE_DISCARDED_EVENT.into(),
                    note: Some("Discarded kept candidate.".into()),
                    from_status: None,
                    to_status: None,
                    operation_id: None,
                    decision: None,
                    surface: None,
                    caller: None,
                }],
                ..Default::default()
            },
        );
        assert_held(&f, &f.task, "pilot_assessment_stale", true);
        assert_auto_pilot_selected(&f, &f.task, true);
        assert_routine_pending(&f, &f.task, true);
    }

    // 6. Task changed in ways `task_digest` covers that the walk does not undo
    //    (leaving description and acceptance criteria untouched so
    //    `pilot_requirements_stale` is false).
    for edit in ["plan", "crew", "complexity", "context_files"] {
        let (f, _) = published_requeue(true);
        seed_old_feasibility_pilot(&f, &f.task, json!({}), &"5".repeat(64));
        let params = match edit {
            "plan" => TaskUpdateParams {
                plan: Some("Different plan not undone by the walk.".into()),
                ..Default::default()
            },
            "crew" => TaskUpdateParams {
                crew: Some(Some("fixture".into())),
                ..Default::default()
            },
            "complexity" => TaskUpdateParams {
                complexity: Some(TaskComplexity::Hard),
                ..Default::default()
            },
            "context_files" => TaskUpdateParams {
                context_files: Some(vec!["file:source.txt".into(), "file:extra.txt".into()]),
                ..Default::default()
            },
            _ => unreachable!(),
        };
        task::update_task_as_human(&f.runtime, &f.task, params, "human:fixture".into()).unwrap();
        assert_held(&f, &f.task, "pilot_assessment_stale", true);
        assert_auto_pilot_selected(&f, &f.task, true);
        assert_routine_pending(&f, &f.task, true);
    }

    // 7a. Publication record cannot be read: corrupt stored pipeline state in SQLite.
    {
        let (f, _) = published_requeue(true);
        seed_old_feasibility_pilot(&f, &f.task, json!({}), &"6".repeat(64));
        f.runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .with_transaction(|tx| {
                tx.connection()
                    .execute(
                        "UPDATE job_run_states SET pipeline_state_json = ?1 WHERE run_id = ?2",
                        ["{corrupt", f.source.run_id.as_str()],
                    )
                    .unwrap();
                Ok(())
            })
            .unwrap();
        // Fails closed: dispatch is held/refused, and automatic pilots do not
        // clobber the task while its publication state cannot be read.
        assert_held(&f, &f.task, "pilot_assessment_stale", true);
        assert_auto_pilot_selected(&f, &f.task, false);
        assert_routine_pending(&f, &f.task, false);
    }

    // 7b. Publication record cannot be read: corrupt stored job run row in SQLite.
    {
        let (f, _) = published_requeue(true);
        seed_old_feasibility_pilot(&f, &f.task, json!({}), &"7".repeat(64));
        f.runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .with_transaction(|tx| {
                tx.connection()
                    .execute(
                        "UPDATE job_runs SET input_json = ?1 WHERE run_id = ?2",
                        ["{corrupt", f.source.run_id.as_str()],
                    )
                    .unwrap();
                Ok(())
            })
            .unwrap();
        assert_held(&f, &f.task, "pilot_assessment_stale", true);
        assert_auto_pilot_selected(&f, &f.task, false);
        assert_routine_pending(&f, &f.task, false);
    }
}

/// A backlog task requeued onto its failure-handoff pull request, assessed
/// under older feasibility rules.
fn old_pilot_on_requeued_failure_handoff() -> Fixture {
    let (f, _) = drained_handoff_fixture();
    requeue(&f, false).unwrap();
    seed_old_feasibility_pilot(&f, &f.task, json!({}), &"8".repeat(64));
    f
}

/// A requeued failure-handoff publication the next run would adopt stays off
/// automatic pilots and stale feasibility holds, gets no published-resume lock
/// bypass, and is adopted as it was. A finding, a changed task, a discard, a
/// missing receipt or an unreadable record still holds it.
pub(super) fn requeued_failure_handoffs_keep_pilots_off_only_while_adoptable() {
    let f = old_pilot_on_requeued_failure_handoff();
    let before = get_task(&f, &f.task);

    assert_auto_pilot_selected(&f, &f.task, false);
    assert_routine_pending(&f, &f.task, false);
    let after = get_task(&f, &f.task);
    assert_eq!(after.context_files, before.context_files);
    assert_eq!(after.crew, before.crew);
    assert_eq!(after.crew_source, before.crew_source);

    let readiness = workspace_auto_readiness(&f.runtime, &[], None, 50, &[]).unwrap();
    let row = readiness["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["task_id"] == f.task)
        .unwrap();
    assert_eq!(row["reason"], "ready", "{row}");
    assert!(row["published_delivery"].is_null(), "{row}");

    // Setup admits the task, so this also proves stale rules hold no dispatch.
    assert_next_run_resumes_the_published_candidate(&f);
    drop(f);

    for case in [
        "finding",
        "discarded",
        "plan",
        "crew",
        "complexity",
        "context_files",
        "receipt_gone",
        "unreadable",
    ] {
        let f = old_pilot_on_requeued_failure_handoff();
        let edit = |params: TaskUpdateParams| {
            task::update_task_as_human(&f.runtime, &f.task, params, "human:fixture".into())
                .unwrap();
        };
        match case {
            "finding" => seed_old_feasibility_pilot(
                &f,
                &f.task,
                json!({"assessment": {"duplicate_of": {
                    "task_id": f.task,
                    "evidence": "Covered by existing work.",
                }}}),
                &"9".repeat(64),
            ),
            "discarded" => edit(TaskUpdateParams {
                discard_candidate: true,
                ..Default::default()
            }),
            "plan" => edit(TaskUpdateParams {
                plan: Some("Different plan not undone by the walk.".into()),
                ..Default::default()
            }),
            "crew" => edit(TaskUpdateParams {
                crew: Some(Some("fixture".into())),
                ..Default::default()
            }),
            "complexity" => edit(TaskUpdateParams {
                complexity: Some(TaskComplexity::Hard),
                ..Default::default()
            }),
            "context_files" => edit(TaskUpdateParams {
                context_files: Some(vec!["file:source.txt".into(), "file:extra.txt".into()]),
                ..Default::default()
            }),
            "receipt_gone" => {
                let mut state =
                    orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
                        .unwrap()
                        .unwrap();
                state.failure_activity_checkpoint = None;
                orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state)
                    .unwrap();
            }
            "unreadable" => f
                .runtime
                .stored()
                .sqlite_store()
                .unwrap()
                .with_transaction(|tx| {
                    tx.connection()
                        .execute(
                            "UPDATE job_run_states SET pipeline_state_json = ?1 WHERE run_id = ?2",
                            ["{corrupt", f.source.run_id.as_str()],
                        )
                        .unwrap();
                    Ok(())
                })
                .unwrap(),
            _ => unreachable!(),
        }
        let (reason, selected) = match case {
            "finding" => ("pilot_duplicate", false),
            "unreadable" => ("pilot_assessment_stale", false),
            _ => ("pilot_assessment_stale", true),
        };
        assert_held(&f, &f.task, reason, false);
        assert_auto_pilot_selected(&f, &f.task, selected);
        assert_routine_pending(&f, &f.task, selected);
    }
}
