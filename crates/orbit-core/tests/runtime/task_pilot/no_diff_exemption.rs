//! Only the `task_pilot` routine (and its downstream preparation/execution)
//! skips `no-diff-expected` and its alias `no-diff-needed`. Explicit CLI,
//! dashboard, MCP, decision, edit, creation and child triggers still pilot
//! those tags without `--force`, while `no-pilot` remains excluded everywhere
//! unless forced, and gaining a no-diff tag continues to clear prior pilot
//! holds and warnings.

use orbit_common::{DecisionRefusalCode, NotFoundKind, OrbitError, TaskPilotRefusalCode};
use orbit_core::app::run::{TaskPilotRefusal, TaskPilotSubmitError};
use orbit_core::app::task;
use orbit_core::app::task::TaskUpdateParams;
use orbit_core::runtime::context::ActorIdentity;
use orbit_engine::RunLifecycle;
use orbit_types::task::{
    DecisionAction, DecisionBinding, DecisionGate, DecisionOptionInput, DecisionRequest,
    DecisionRequestState, NO_DIFF_WORK_CLASS, ReadinessStage, TaskComplexity, TaskPilotState,
    decision_option_answers, readiness_gaps, work_class,
};
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::telemetry::incident::{FailureClass, classify_failure};
use orbit_types::workflow::{JobRunTrigger, JobRunTriggerKind};

use super::admission::{assert_admission, assess_disposition, hu, task_at_status, to_backlog};
use super::freshness::apply_explicit_pilot_assessment;
use super::*;

const ROUTINE_SKIP_TAGS: [&str; 3] = ["no-diff-expected", "no-diff-needed", "no-pilot"];

const NO_DIFF_TAGS: [&str; 2] = ["no-diff-expected", "no-diff-needed"];

fn tag(workspace: &Workspace, task: &Task, tag: &str) {
    set_tags(workspace, task, &[tag]);
}

fn set_tags(workspace: &Workspace, task: &Task, tags: &[&str]) {
    task::update_task_as_human(
        &workspace.runtime,
        &task.id,
        TaskUpdateParams {
            tags: Some(tags.iter().map(|t| (*t).to_string()).collect()),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .unwrap();
}

fn pilot_runs(workspace: &Workspace) -> Vec<orbit_types::workflow::JobRun> {
    workspace.jobs.list_job_runs("task_pilot_pipeline").unwrap()
}

fn human_actor(workspace: &Workspace) -> Run {
    orbit_core::runtime::with_actor(
        runtime_at(
            &workspace.runtime.base().global_root(),
            &workspace.repo.join(".orbit"),
        ),
        ActorIdentity::human("human:operator"),
    )
}

fn raise_blocked_repilot_request(workspace: &Workspace, task_id: &str) -> DecisionRequest {
    task::update_task_as_human(
        &workspace.runtime,
        task_id,
        TaskUpdateParams {
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .unwrap();
    task::update_task_as_human(
        &workspace.runtime,
        task_id,
        TaskUpdateParams {
            status: Some(TaskStatus::Blocked),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .unwrap();
    let blocked_at = task::get_task_history(workspace.runtime.stored(), task_id)
        .unwrap()
        .iter()
        .rfind(|entry| entry.to_status == Some(TaskStatus::Blocked))
        .expect("task recorded blocked transition")
        .at;
    let answers = decision_option_answers(
        &[
            DecisionOptionInput {
                summary: "Re-pilot the task".into(),
                consequence: "Returns the task to backlog and submits one pilot.".into(),
                rewrite: None,
                action: Some(DecisionAction::RePilot),
            },
            DecisionOptionInput {
                summary: "Reject".into(),
                consequence: "Rejects the blocked task.".into(),
                rewrite: None,
                action: Some(DecisionAction::Reject),
            },
        ],
        1,
    )
    .unwrap();
    let request = DecisionRequest::new(
        task_id.to_string(),
        DecisionGate::BlockTriage,
        answers,
        DecisionBinding::BlockEpisode {
            episode: blocked_at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
        },
        "block_triage".to_string(),
        Utc::now().max(blocked_at),
    );
    orbit_core::test_support::EngineHost::new(&workspace.runtime)
        .apply_task_automation_update(
            task_id,
            orbit_engine::TaskAutomationUpdate {
                append_history: vec![request.history_entry("system")],
                ..Default::default()
            },
        )
        .unwrap();
    request
}

fn prepare_explicit(
    workspace: &Workspace,
    task: &Task,
    run_id: Option<&str>,
    force: bool,
) -> Value {
    let mut input = json!({
        "task_ids": [task.id],
        "workspace_path": workspace.repo,
        "base_branch": "main",
    });
    if let Some(run_id) = run_id {
        input["run_id"] = json!(run_id);
    }
    if force {
        input["force_no_diff"] = json!(true);
    }
    workspace.action("prepare_task_pilot", input)
}

fn apply_verified_no_diff_result(workspace: &Workspace, prepared: &Value, task: &Task) {
    let revision = prepared["source"]["source_revision"].as_str().unwrap();
    let tree = workspace
        .git(&["rev-parse", &format!("{revision}^{{tree}}")])
        .trim()
        .to_string();
    let assessment = json!({
        "task_id": task.id,
        "observed_revision": revision,
        "observed_tree": tree,
        "context_files_before": task.context_files,
        "context_files_after": [],
        "disposition": "verified_no_diff",
        "evidence": "The deliverable lies outside the repository.",
        "recommended_crew": "fixture",
        "recommended_complexity": "low",
        "confidence": "high",
        "assessment_rationale": "Checked against the pinned source revision.",
        "validation_approach": "Manual non-routine verification.",
        "evidence_gaps": [],
        "reassessment_triggers": [],
        "blocked_by": [],
        "adr_conflicts": [],
        "utility_warnings": [],
        "surface_warnings": [],
        "duplicate_of": null,
        "already_landed": null,
    });
    let applied = workspace.action(
        "apply_task_pilot_results",
        json!({
            "workspace_path": workspace.repo,
            "prepared": prepared,
            "results": [{"partition_index": 0, "task_ids": [task.id], "tasks": [assessment]}],
        }),
    );
    assert_eq!(applied["status"], "succeeded", "{applied}");
}

/// ORB-37292-style blocked task with `no-diff-expected` (and `no-diff-needed`):
/// answering option 1 (`re_pilot`) without force submits one pilot run without
/// `force_no_diff`, records the answer, completes selection/assessment, and
/// handles replay and genuine submission failures cleanly.
fn blocked_no_diff_decision_repilot_submits_once_and_handles_replay_and_failure() {
    for no_diff_tag in NO_DIFF_TAGS {
        let mut workspace = Workspace::new();
        workspace.install_pilot_job();
        workspace.own_substitute_workers();
        let created = task::add_task(
            &workspace.runtime,
            TaskAddParams {
                title: format!("blocked {no_diff_tag} decision"),
                description: "Verify external deliverable.".into(),
                acceptance_criteria: vec!["Recorded outside the repository.".into()],
                tags: vec![no_diff_tag.into()],
                status: Some(TaskStatus::Backlog),
                ..Default::default()
            },
        )
        .unwrap();
        let request = raise_blocked_repilot_request(&workspace, &created.id);
        let human = human_actor(&workspace);

        let answered = task::answer_decision_request_as_human(
            &human,
            &request.id,
            "1",
            Some("re-pilot after block".into()),
            "human:operator".into(),
            Some("cli".into()),
        )
        .unwrap();
        assert_eq!(answered.state, DecisionRequestState::Answered);
        assert_eq!(
            task::get_task(workspace.runtime.stored(), &created.id)
                .unwrap()
                .status,
            TaskStatus::Backlog
        );

        let runs = pilot_runs(&workspace);
        assert_eq!(runs.len(), 1, "{no_diff_tag}: expected one pilot run");
        let run_input = runs[0].input.as_ref().expect("pilot run input");
        assert_eq!(run_input["task_ids"], json!([created.id]));
        assert_ne!(run_input.get("force_no_diff"), Some(&json!(true)));

        // Downstream preparation for that non-routine run selects the task.
        let stored_task = task::get_task(workspace.runtime.stored(), &created.id).unwrap();
        let prepared = prepare_explicit(&workspace, &stored_task, Some(&runs[0].run_id), false);
        assert_eq!(prepared["task_ids"], json!([created.id]), "{prepared}");
        assert_eq!(prepared["excluded"], json!([]), "{prepared}");
        apply_verified_no_diff_result(&workspace, &prepared, &stored_task);

        // Replay of the answered request fails closed with RequestSuperseded
        // and submits no second run.
        let replay = task::answer_decision_request_as_human(
            &human,
            &request.id,
            "1",
            None,
            "human:operator".into(),
            Some("cli".into()),
        )
        .unwrap_err();
        assert_eq!(
            replay.wire_code(),
            orbit_common::OrbitError::decision_refused(DecisionRefusalCode::RequestSuperseded, "")
                .wire_code(),
            "{replay}"
        );
        assert_eq!(pilot_runs(&workspace).len(), 1);
        let _ = orbit_core::app::run::cancel_job_run(&workspace.runtime, &runs[0].run_id);
    }

    // Genuine submission failure case 1: missing pilot job fails preflight before editing task.
    let missing_ws = Workspace::new();
    let missing_task = task::add_task(
        &missing_ws.runtime,
        TaskAddParams {
            title: "missing pilot job".into(),
            description: "External task.".into(),
            tags: vec!["no-diff-expected".into()],
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap();
    let missing_req = raise_blocked_repilot_request(&missing_ws, &missing_task.id);
    let err = task::answer_decision_request_as_human(
        &human_actor(&missing_ws),
        &missing_req.id,
        "1",
        None,
        "human:operator".into(),
        Some("cli".into()),
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            OrbitError::NotFound {
                kind: NotFoundKind::Job,
                ..
            }
        ),
        "expected missing pilot job to propagate as NotFound(Job), got: {err:?}"
    );
    assert_eq!(
        task::get_task(missing_ws.runtime.stored(), &missing_task.id)
            .unwrap()
            .status,
        TaskStatus::Blocked
    );
    assert_eq!(
        task::get_decision_request(&missing_ws.runtime, &missing_req.id)
            .unwrap()
            .unwrap()
            .state,
        DecisionRequestState::Open
    );
    assert!(pilot_runs(&missing_ws).is_empty());

    // Genuine submission failure case 2: disabled pilot job passes preflight, moves task,
    // fails submission, and leaves the decision resolution unrecorded (still Open).
    let disabled_ws = Workspace::new();
    let jobs_dir = disabled_ws
        .runtime
        .base()
        .global_root()
        .join("resources/jobs");
    std::fs::create_dir_all(&jobs_dir).unwrap();
    std::fs::write(
        jobs_dir.join("task_pilot_pipeline.yaml"),
        serde_json::json!({
            "schemaVersion": 2,
            "kind": "Job",
            "metadata": {"name": "task_pilot_pipeline"},
            "spec": {"state": "disabled", "kind": "workflow", "steps": []}
        })
        .to_string(),
    )
    .unwrap();
    let disabled_task = task::add_task(
        &disabled_ws.runtime,
        TaskAddParams {
            title: "disabled pilot job".into(),
            description: "External task.".into(),
            tags: vec!["no-diff-expected".into()],
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap();
    let disabled_req = raise_blocked_repilot_request(&disabled_ws, &disabled_task.id);
    let err = task::answer_decision_request_as_human(
        &human_actor(&disabled_ws),
        &disabled_req.id,
        "1",
        None,
        "human:operator".into(),
        Some("cli".into()),
    )
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("pilot request failed and the decision resolution was not recorded"),
        "{err}"
    );
    let disabled_state = task::get_decision_request(&disabled_ws.runtime, &disabled_req.id)
        .unwrap()
        .unwrap();
    assert_eq!(disabled_state.state, DecisionRequestState::Superseded);
    assert!(disabled_state.resolution.is_none());
    assert_eq!(
        task::get_task(disabled_ws.runtime.stored(), &disabled_task.id)
            .unwrap()
            .status,
        TaskStatus::Backlog
    );
    assert!(pilot_runs(&disabled_ws).is_empty());
}

/// The seeded `task_pilot` routine (`task-pilot-<workspace>`, both with the
/// shipped template and when its YAML omits the optional `eligibility` block)
/// excludes `no-diff-expected`, its alias `no-diff-needed`, and `no-pilot` at
/// observation, admission and downstream preparation unless forced.
fn task_pilot_routine_skips_tagged_tasks_and_downstream_preparation() {
    for omit_eligibility in [false, true] {
        for exempt in ["none", "no-diff-expected", "no-diff-needed", "no-pilot"] {
            let mut workspace = Workspace::new();
            workspace.install_pilot_job();
            workspace.own_substitute_workers();
            let routine = if omit_eligibility {
                workspace.seed_task_pilot_routine_without_eligibility()
            } else {
                workspace.seed_task_pilot_routine()
            };
            let task = workspace.task("edited requirements");
            apply_explicit_pilot_assessment(&workspace, &task, false);
            if exempt != "none" {
                tag(&workspace, &task, exempt);
            }
            // Footprint readiness wait uses `FootprintPilots::prepares_until`:
            // an unassessed/empty-footprint backlog task waits as
            // `awaiting_footprint` for the control case, while `no-diff-needed`
            // is excluded by the seeded routine even when `eligibility` is
            // omitted.
            if matches!(exempt, "none" | "no-diff-needed") {
                let backlog_ws = Workspace::new();
                if omit_eligibility {
                    backlog_ws.seed_task_pilot_routine_without_eligibility();
                } else {
                    backlog_ws.seed_task_pilot_routine();
                }
                let backlog_task = task::add_task(
                    &backlog_ws.runtime,
                    TaskAddParams {
                        title: format!("footprint wait {exempt}"),
                        description: "Check backlog readiness wait.".into(),
                        complexity: TaskComplexity::Low,
                        tags: if exempt == "none" {
                            vec![]
                        } else {
                            vec![exempt.into()]
                        },
                        status: Some(TaskStatus::Backlog),
                        ..Default::default()
                    },
                )
                .unwrap();
                let drain_run = backlog_ws
                    .jobs
                    .insert_job_run(
                        "workspace_auto_pipeline",
                        1,
                        Utc::now(),
                        Some(json!({})),
                        None,
                    )
                    .unwrap();
                orbit_core::app::run::write_run_state(
                    backlog_ws.runtime.stored(),
                    &drain_run.run_id,
                    &PipelineState::new(drain_run.run_id.clone(), drain_run.job_id, json!({})),
                )
                .unwrap();
                backlog_ws
                    .jobs
                    .mark_job_run_running(&drain_run.run_id, Utc::now(), std::process::id())
                    .unwrap();
                let listed = orbit_core::test_support::EngineHost::new(&backlog_ws.runtime)
                    .run_deterministic(
                        "classify_workspace_auto_tasks",
                        &json!({}),
                        &json!({"run_id": drain_run.run_id, "max_active_leaf_runs": 2}),
                        orbit_tools::ToolContext::default(),
                    )
                    .unwrap();
                let awaiting =
                    listed["deferred_conflicts"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|entry| {
                            entry["task_id"] == backlog_task.id
                                && entry["reason"] == "awaiting_footprint"
                        });
                assert_eq!(
                    awaiting,
                    exempt == "none",
                    "{exempt} (omit_eligibility={omit_eligibility}): {listed}"
                );
            }

            let now = Utc::now();
            evaluate_routine(&workspace.runtime, &routine, false, now).unwrap();
            orbit_core::adapter::tool_execution::run_tool(
                &workspace.runtime,
                "orbit.task.update",
                json!({"id": task.id, "model": "codex", "description": "Changed requirements."}),
            )
            .unwrap();
            evaluate_routine(&workspace.runtime, &routine, false, now).unwrap();
            let due = evaluate_routine(
                &workspace.runtime,
                &routine,
                false,
                now + Duration::minutes(11),
            )
            .unwrap();
            let members = due.state.unwrap().members.unwrap();
            if let Some(attempt) = &members.active
                && let Some(run_id) = &attempt.action_id
            {
                orbit_core::app::run::cancel_job_run(&workspace.runtime, run_id).unwrap();
            }
            if exempt == "none" {
                assert!(
                    members.active.is_some(),
                    "the control edit starts a pilot (omit_eligibility={omit_eligibility})"
                );
                continue;
            }
            assert!(
                members.active.is_none(),
                "{exempt} (omit_eligibility={omit_eligibility}): the routine piloted it"
            );
            assert!(
                !members.pending.contains_key(&task.id),
                "{exempt} (omit_eligibility={omit_eligibility})"
            );
            assert!(
                pilot_runs(&workspace).is_empty(),
                "{exempt} (omit_eligibility={omit_eligibility})"
            );
        }

        // Admission exclusion: a task observed into `pending` before being
        // tagged `no-diff-expected` / `no-diff-needed` / `no-pilot` is retired
        // at admission even when `eligibility` is omitted.
        for exempt in ROUTINE_SKIP_TAGS {
            let mut workspace = Workspace::new();
            workspace.install_pilot_job();
            workspace.own_substitute_workers();
            let routine = if omit_eligibility {
                workspace.seed_task_pilot_routine_without_eligibility()
            } else {
                workspace.seed_task_pilot_routine()
            };
            let task = workspace.task("tagged while pending");
            let now = Utc::now();
            let observed = evaluate_routine(&workspace.runtime, &routine, false, now).unwrap();
            assert!(
                observed
                    .state
                    .unwrap()
                    .members
                    .unwrap()
                    .pending
                    .contains_key(&task.id)
            );
            tag(&workspace, &task, exempt);
            let due = evaluate_routine(
                &workspace.runtime,
                &routine,
                false,
                now + Duration::minutes(11),
            )
            .unwrap();
            let members = due.state.unwrap().members.unwrap();
            assert!(
                members.active.is_none(),
                "{exempt} (omit_eligibility={omit_eligibility}): admission must retire tagged member"
            );
            assert!(
                !members.pending.contains_key(&task.id),
                "{exempt} (omit_eligibility={omit_eligibility})"
            );
            assert!(pilot_runs(&workspace).is_empty(), "{exempt}");
        }

        // Downstream preparation of the seeded `task_pilot` routine run
        // (claimed or trigger-provenance) excludes `no-diff-expected` /
        // `no-diff-needed` / `no-pilot` unless forced.
        for exempt in ROUTINE_SKIP_TAGS {
            let workspace = Workspace::new();
            let routine = if omit_eligibility {
                workspace.seed_task_pilot_routine_without_eligibility()
            } else {
                workspace.seed_task_pilot_routine()
            };
            let task = workspace.task("tagged after admission");
            evaluate_routine(&workspace.runtime, &routine, false, Utc::now()).unwrap();
            let attempt = workspace.admitted_batch_for(&routine.name, &[&task], 2);
            tag(&workspace, &task, exempt);
            let claimed = super::source_moves::prepare_claim(&workspace, &attempt);
            assert_eq!(claimed["task_ids"], json!([]), "{exempt}: {claimed}");
            assert_eq!(
                claimed["excluded_by_reason"]["no_diff_task"], 1,
                "{claimed}"
            );

            for use_state_trigger in [false, true] {
                let workspace = Workspace::new();
                let routine = if omit_eligibility {
                    workspace.seed_task_pilot_routine_without_eligibility()
                } else {
                    workspace.seed_task_pilot_routine()
                };
                let task = workspace.task("routine downstream exclusion");
                tag(&workspace, &task, exempt);
                let trigger = if use_state_trigger {
                    let consumer =
                        consumer_key(workspace.runtime.stored(), "routine", &routine.name).unwrap();
                    JobRunTrigger::state_routine(&routine.name, &consumer)
                } else {
                    JobRunTrigger::routine(&routine.name, "2026-12-01T00:00:00Z")
                };
                let run = workspace
                    .jobs
                    .insert_job_run("task_pilot_pipeline", 1, Utc::now(), None, None)
                    .unwrap();
                let mut state = PipelineState::new(run.run_id.clone(), run.job_id, json!({}));
                state.trigger = Some(trigger);
                orbit_core::app::run::write_run_state(
                    workspace.runtime.stored(),
                    &run.run_id,
                    &state,
                )
                .unwrap();

                let skipped = prepare_explicit(&workspace, &task, Some(&run.run_id), false);
                assert_eq!(skipped["task_ids"], json!([]), "{exempt}: {skipped}");
                assert_eq!(
                    skipped["excluded"],
                    json!([{"task_id": task.id, "reason": "no_diff_task"}]),
                    "{exempt}: {skipped}"
                );

                let auto_input = json!({
                    "workspace_path": workspace.repo,
                    "base_branch": "main",
                    "run_id": run.run_id,
                });
                let skipped_auto = workspace.action("prepare_task_pilot", auto_input);
                assert_eq!(
                    skipped_auto["task_ids"],
                    json!([]),
                    "{exempt}: {skipped_auto}"
                );
                assert_eq!(
                    skipped_auto["excluded_by_reason"]["no_diff_task"], 1,
                    "{exempt}: {skipped_auto}"
                );

                let forced = prepare_explicit(&workspace, &task, Some(&run.run_id), true);
                assert_eq!(forced["task_ids"], json!([task.id]), "{exempt}: {forced}");
            }
        }
    }

    // Provenance fallback: if `task_pilot.yaml` is removed while an admitted run
    // is in flight, `.orbit-managed-assets.json` still identifies the seeded name.
    let workspace = Workspace::new();
    let routine = workspace.seed_task_pilot_routine();
    let task = workspace.task("provenance fallback");
    tag(&workspace, &task, "no-diff-expected");
    std::fs::remove_file(workspace.repo.join(".orbit/routines/task_pilot.yaml")).unwrap();
    let run = workspace
        .jobs
        .insert_job_run("task_pilot_pipeline", 1, Utc::now(), None, None)
        .unwrap();
    let mut state = PipelineState::new(run.run_id.clone(), run.job_id, json!({}));
    state.trigger = Some(JobRunTrigger::routine(
        &routine.name,
        "2026-12-01T00:00:00Z",
    ));
    orbit_core::app::run::write_run_state(workspace.runtime.stored(), &run.run_id, &state).unwrap();
    let skipped = prepare_explicit(&workspace, &task, Some(&run.run_id), false);
    assert_eq!(skipped["task_ids"], json!([]), "{skipped}");
    assert_eq!(
        skipped["excluded"],
        json!([{"task_id": task.id, "reason": "no_diff_task"}]),
        "{skipped}"
    );
}

/// A preparation claim identifies its own routine even without a stored trigger.
fn unrelated_routine_respects_only_its_own_no_diff_filters() {
    for exempt in NO_DIFF_TAGS {
        let workspace = Workspace::new();
        let task = workspace.task("unrelated state pilot");
        tag(&workspace, &task, exempt);
        let now = Utc::now();
        let mut routine = pilot_routine();
        let observed = evaluate_routine(&workspace.runtime, &routine, false, now).unwrap();
        assert!(
            observed
                .state
                .unwrap()
                .members
                .unwrap()
                .pending
                .contains_key(&task.id)
        );
        let attempt = workspace.admitted_batch(&[&task], 2);
        let prepared = super::source_moves::prepare_claim(&workspace, &attempt);
        assert_eq!(
            prepared["task_ids"],
            json!([task.id]),
            "{exempt}: {prepared}"
        );

        let workspace = Workspace::new();
        let task = workspace.task("custom state filter");
        tag(&workspace, &task, exempt);
        let eligibility = &mut routine.trigger.state.as_mut().unwrap().eligibility;
        eligibility.exclude_tags = vec![exempt.into()];
        let filtered = evaluate_routine(&workspace.runtime, &routine, true, now).unwrap();
        let members = filtered.state.unwrap().members.unwrap();
        assert_eq!(
            members.withheld[&task.id],
            format!("excluded_tag: {exempt}")
        );
        assert!(!members.pending.contains_key(&task.id));

        for trigger in [
            JobRunTrigger::routine("fixture-pilot", "2026-12-01T00:00:00Z"),
            JobRunTrigger::state_routine("fixture-pilot", "host/ws/routine/fixture-pilot"),
        ] {
            let workspace = Workspace::new();
            let task = workspace.task("unrelated downstream pilot");
            tag(&workspace, &task, exempt);
            let run = workspace
                .jobs
                .insert_job_run("task_pilot_pipeline", 1, now, None, None)
                .unwrap();
            let mut state = PipelineState::new(run.run_id.clone(), run.job_id, json!({}));
            state.trigger = Some(trigger);
            orbit_core::app::run::write_run_state(workspace.runtime.stored(), &run.run_id, &state)
                .unwrap();
            let selected = prepare_explicit(&workspace, &task, Some(&run.run_id), false);
            assert_eq!(
                selected["task_ids"],
                json!([task.id]),
                "{exempt}: {selected}"
            );
        }

        // An unrelated preparation routine in `.orbit/routines/` (even one
        // whose name shares the `task-pilot-` prefix) still pilots no-diff
        // tasks when its own eligibility omits `no-diff-expected` / `no-diff-needed`.
        let custom_ws = Workspace::new();
        let custom_task = custom_ws.task("custom pilot sharing prefix");
        tag(&custom_ws, &custom_task, exempt);
        let mut custom_routine = pilot_routine();
        custom_routine.name = "task-pilot-copy".into();
        let routines_dir = custom_ws.repo.join(".orbit/routines");
        std::fs::create_dir_all(&routines_dir).unwrap();
        std::fs::write(
            routines_dir.join("custom_pilot.yaml"),
            serde_yaml::to_string(&custom_routine).unwrap(),
        )
        .unwrap();
        let observed = evaluate_routine(&custom_ws.runtime, &custom_routine, false, now).unwrap();
        assert!(
            observed
                .state
                .unwrap()
                .members
                .unwrap()
                .pending
                .contains_key(&custom_task.id),
            "{exempt}: custom routine must not inherit task_pilot no-diff exclusion"
        );
        let attempt = custom_ws.admitted_batch_for("task-pilot-copy", &[&custom_task], 2);
        let prepared = super::source_moves::prepare_claim(&custom_ws, &attempt);
        assert_eq!(
            prepared["task_ids"],
            json!([custom_task.id]),
            "{exempt}: {prepared}"
        );

        // A distinct custom routine in `task_pilot.yml` is not the seeded
        // `task_pilot.yaml`, even with the seed installed beside it: only the
        // seed keeps the implicit no-diff exclusion.
        let yml_ws = Workspace::new();
        let seeded = yml_ws.seed_task_pilot_routine();
        let yml_task = yml_ws.task("custom routine in task_pilot.yml");
        tag(&yml_ws, &yml_task, exempt);
        let mut yml_routine = pilot_routine();
        yml_routine.name = "custom-audit".into();
        std::fs::write(
            yml_ws.repo.join(".orbit/routines/task_pilot.yml"),
            serde_yaml::to_string(&yml_routine).unwrap(),
        )
        .unwrap();
        let observed = evaluate_routine(&yml_ws.runtime, &yml_routine, false, now).unwrap();
        assert!(
            observed
                .state
                .unwrap()
                .members
                .unwrap()
                .pending
                .contains_key(&yml_task.id),
            "{exempt}: custom routine in task_pilot.yml must not inherit the seeded exclusion"
        );
        let attempt = yml_ws.admitted_batch_for("custom-audit", &[&yml_task], 2);
        let prepared = super::source_moves::prepare_claim(&yml_ws, &attempt);
        assert_eq!(
            prepared["task_ids"],
            json!([yml_task.id]),
            "{exempt}: {prepared}"
        );
        let seeded_view = evaluate_routine(&yml_ws.runtime, &seeded, false, now).unwrap();
        let members = seeded_view.state.unwrap().members.unwrap();
        assert_eq!(
            members.withheld[&yml_task.id],
            format!("excluded_tag: {exempt}"),
            "{exempt}: the seeded routine keeps its exclusion"
        );
    }
}

/// Non-routine triggers (manual CLI, dashboard, MCP, decision, edit `--repilot`,
/// child and direct unforced preparation) all submit and select `no-diff-expected`
/// and `no-diff-needed` without `--force`.
fn non_routine_triggers_pilot_no_diff_tasks_through_actual_selection() {
    let triggers = [
        ("cli", JobRunTrigger::cli()),
        ("dashboard", JobRunTrigger::dashboard()),
        ("mcp", JobRunTrigger::mcp()),
        ("child", JobRunTrigger::child()),
    ];
    for no_diff_tag in NO_DIFF_TAGS {
        for (label, trigger) in &triggers {
            let mut workspace = Workspace::new();
            workspace.install_pilot_job();
            workspace.own_substitute_workers();
            let task = task::add_task(
                &workspace.runtime,
                TaskAddParams {
                    title: format!("{label} {no_diff_tag}"),
                    description: "Non-routine trigger fixture.".into(),
                    tags: vec![no_diff_tag.into()],
                    status: Some(TaskStatus::Proposed),
                    ..Default::default()
                },
            )
            .unwrap();

            let submitted = orbit_core::app::run::submit_explicit_task_pilot(
                &workspace.runtime,
                &task.id,
                Some("operator"),
                trigger.clone(),
            )
            .unwrap_or_else(|error| panic!("{label}/{no_diff_tag}: {error}"));
            let run = workspace
                .jobs
                .get_job_run(&submitted.run_id)
                .unwrap()
                .unwrap();
            let input = run.input.expect("submitted input");
            assert_eq!(input["task_ids"], json!([task.id]));
            assert_ne!(input.get("force_no_diff"), Some(&json!(true)));

            // Actual assessment selection on explicit + non-routine automatic discovery.
            let prepared = prepare_explicit(&workspace, &task, Some(&submitted.run_id), false);
            assert_eq!(
                prepared["task_ids"],
                json!([task.id]),
                "{label}/{no_diff_tag}: {prepared}"
            );
            assert_eq!(
                prepared["excluded"],
                json!([]),
                "{label}/{no_diff_tag}: {prepared}"
            );

            let auto = workspace.action(
                "prepare_task_pilot",
                json!({
                    "workspace_path": workspace.repo,
                    "base_branch": "main",
                    "run_id": submitted.run_id,
                }),
            );
            assert_eq!(
                auto["task_ids"],
                json!([task.id]),
                "{label}/{no_diff_tag}: {auto}"
            );

            apply_verified_no_diff_result(&workspace, &prepared, &task);
            let _ = orbit_core::app::run::cancel_job_run(&workspace.runtime, &submitted.run_id);
        }

        // Edit path: `orbit.task.update` with `repilot: true` on a no-diff task.
        let mut edit_ws = Workspace::new();
        edit_ws.install_pilot_job();
        edit_ws.own_substitute_workers();
        let edit_task = edit_ws.task("edit repilot no-diff");
        tag(&edit_ws, &edit_task, no_diff_tag);
        {
            let _operator = orbit_common::test_env::scoped([("ORBIT_OPERATOR", Some("1"))]);
            let human = orbit_core::runtime::with_actor(
                orbit_core::test_support::with_runtime_env(
                    runtime_at(
                        &edit_ws.runtime.base().global_root(),
                        &edit_ws.repo.join(".orbit"),
                    ),
                    orbit_common::EnvSnapshot::capture(),
                ),
                ActorIdentity::human("human:operator"),
            );
            orbit_core::adapter::tool_execution::run_tool(
                &human,
                "orbit.task.update",
                json!({
                    "id": edit_task.id,
                    "workspace": edit_ws.repo,
                    "description": "Updated non-routine description.",
                    "repilot": true,
                }),
            )
            .unwrap();
        }
        let runs = pilot_runs(&edit_ws);
        assert_eq!(
            runs.len(),
            1,
            "{no_diff_tag}: edit repilot submitted one run"
        );
        let stored_edit = task::get_task(edit_ws.runtime.stored(), &edit_task.id).unwrap();
        let prepared = prepare_explicit(&edit_ws, &stored_edit, Some(&runs[0].run_id), false);
        assert_eq!(prepared["task_ids"], json!([edit_task.id]), "{prepared}");
        let _ = orbit_core::app::run::cancel_job_run(&edit_ws.runtime, &runs[0].run_id);

        // Direct explicit preparation without a run_id / routine claim selects it too.
        let direct_ws = Workspace::new();
        let direct_task = direct_ws.task("direct prepare no-diff");
        tag(&direct_ws, &direct_task, no_diff_tag);
        let direct = prepare_explicit(&direct_ws, &direct_task, None, false);
        assert_eq!(direct["task_ids"], json!([direct_task.id]), "{direct}");

        // Decision re_pilot via dashboard maps to JobRunTriggerKind::Dashboard
        // and succeeds for `no-diff-expected` / `no-diff-needed` too.
        let mut dash_ws = Workspace::new();
        dash_ws.install_pilot_job();
        dash_ws.own_substitute_workers();
        let dash_task = task::add_task(
            &dash_ws.runtime,
            TaskAddParams {
                title: format!("dashboard blocked {no_diff_tag}"),
                description: "Verify external deliverable.".into(),
                tags: vec![no_diff_tag.into()],
                status: Some(TaskStatus::Backlog),
                ..Default::default()
            },
        )
        .unwrap();
        let dash_req = raise_blocked_repilot_request(&dash_ws, &dash_task.id);
        let dash_ans = task::answer_decision_request_as_human(
            &human_actor(&dash_ws),
            &dash_req.id,
            "1",
            None,
            "human:operator".into(),
            Some("dashboard".into()),
        )
        .unwrap();
        assert_eq!(dash_ans.state, DecisionRequestState::Answered);
        let dash_runs = pilot_runs(&dash_ws);
        assert_eq!(dash_runs.len(), 1);
        let dash_state =
            orbit_core::app::run::read_run_state(dash_ws.runtime.stored(), &dash_runs[0].run_id)
                .unwrap()
                .unwrap();
        assert_eq!(
            dash_state.trigger.map(|t| t.kind),
            Some(JobRunTriggerKind::Dashboard)
        );
        let dash_stored = task::get_task(dash_ws.runtime.stored(), &dash_task.id).unwrap();
        let dash_prep = prepare_explicit(&dash_ws, &dash_stored, Some(&dash_runs[0].run_id), false);
        assert_eq!(dash_prep["task_ids"], json!([dash_task.id]), "{dash_prep}");
        let _ = orbit_core::app::run::cancel_job_run(&dash_ws.runtime, &dash_runs[0].run_id);

        // Creation + auto-task creation path with `no-diff-expected`.
        let create_ws = Workspace::new();
        let created = task::add_task(
            &create_ws.runtime,
            TaskAddParams {
                title: format!("created {no_diff_tag}"),
                description: "Created non-routine task.".into(),
                tags: vec![no_diff_tag.into(), "auto-task:fixture-scan".into()],
                status: Some(TaskStatus::Backlog),
                ..Default::default()
            },
        )
        .unwrap();
        let created_prep = prepare_explicit(&create_ws, &created, None, false);
        assert_eq!(
            created_prep["task_ids"],
            json!([created.id]),
            "{created_prep}"
        );

        // MCP `orbit.task.repilot` submits without force.
        let mut mcp_ws = Workspace::new();
        mcp_ws.install_pilot_job();
        mcp_ws.own_substitute_workers();
        let mcp_task = mcp_ws.task("mcp repilot no-diff");
        tag(&mcp_ws, &mcp_task, no_diff_tag);
        let mcp_res = {
            let _operator = orbit_common::test_env::scoped([("ORBIT_OPERATOR", Some("1"))]);
            let human = orbit_core::runtime::with_actor(
                orbit_core::test_support::with_runtime_env(
                    runtime_at(
                        &mcp_ws.runtime.base().global_root(),
                        &mcp_ws.repo.join(".orbit"),
                    ),
                    orbit_common::EnvSnapshot::capture(),
                ),
                ActorIdentity::human("human:operator"),
            );
            orbit_core::adapter::tool_execution::run_tool(
                &human,
                "orbit.task.repilot",
                json!({"id": mcp_task.id, "workspace": mcp_ws.repo}),
            )
            .unwrap()
        };
        assert_eq!(mcp_res["task_id"], json!(mcp_task.id), "{mcp_res}");
        let mcp_runs = pilot_runs(&mcp_ws);
        assert_eq!(mcp_runs.len(), 1);
        let _ = orbit_core::app::run::cancel_job_run(&mcp_ws.runtime, &mcp_runs[0].run_id);
    }
}

/// Independent `no-pilot` (including mixed tags), human crew, status, owner,
/// active pilot and delivery protections stay intact; `no-diff-expected` keeps
/// its hold-clearing and delivery semantics.
fn independent_protections_and_mixed_tags_hold() {
    for blocked_tags in [
        vec!["no-pilot"],
        vec!["no-diff-expected", "no-pilot"],
        vec!["no-diff-needed", "no-pilot"],
    ] {
        let mut workspace = Workspace::new();
        workspace.install_pilot_job();
        workspace.own_substitute_workers();
        let task = workspace.task("no-pilot still blocks");
        set_tags(&workspace, &task, &blocked_tags);

        let refused = orbit_core::app::run::submit_explicit_task_pilot(
            &workspace.runtime,
            &task.id,
            Some("operator"),
            JobRunTrigger::cli(),
        )
        .expect_err("no-pilot must still refuse even with no-diff tags");
        match &refused {
            TaskPilotSubmitError::Refused(TaskPilotRefusal::NoDiffTask { task_id, tag }) => {
                assert_eq!(
                    (task_id.as_str(), tag.as_str()),
                    (task.id.as_str(), "no-pilot")
                );
            }
            other => panic!("{blocked_tags:?}: expected NoDiffTask refusal, got {other}"),
        }
        assert_eq!(
            orbit_common::OrbitError::from(refused).wire_code(),
            TaskPilotRefusalCode::NoDiffTask.as_str()
        );
        assert!(pilot_runs(&workspace).is_empty());

        let prepared = prepare_explicit(&workspace, &task, None, false);
        assert_eq!(
            prepared["task_ids"],
            json!([]),
            "{blocked_tags:?}: {prepared}"
        );
        assert_eq!(
            prepared["excluded"],
            json!([{"task_id": task.id, "reason": "no_diff_task"}]),
            "{blocked_tags:?}: {prepared}"
        );
        let forced = prepare_explicit(&workspace, &task, None, true);
        assert_eq!(
            forced["task_ids"],
            json!([task.id]),
            "{blocked_tags:?}: {forced}"
        );
    }

    // Human crew, unsupported status, live pilot run, live delivery run and
    // replica owner still refuse `no-diff-expected`.
    let mut workspace = Workspace::new();
    workspace.install_pilot_job();
    let mut workspace_human = Workspace::with_config(
        "[crews.fixture]\nmodel = \"fixture-model\"\nprovider = \"codex\"\nbackend = \"cli\"\n\
         [crews.dk]\nkind = \"human\"\ndescription = \"Operator work\"\n\
         [workflow]\ndefault_crew = \"fixture\"\n",
    );
    workspace_human.install_pilot_job();
    workspace_human.own_substitute_workers();
    let human_task = task::add_task(
        &workspace_human.runtime,
        TaskAddParams {
            title: "human no-diff".into(),
            description: "Operator task.".into(),
            tags: vec!["no-diff-expected".into()],
            crew: Some("dk".into()),
            status: Some(TaskStatus::Proposed),
            ..Default::default()
        },
    )
    .unwrap();
    let human_refused = orbit_core::app::run::submit_explicit_task_pilot(
        &workspace_human.runtime,
        &human_task.id,
        Some("operator"),
        JobRunTrigger::cli(),
    )
    .expect_err("human crew still refuses no-diff-expected");
    assert!(
        matches!(
            human_refused,
            TaskPilotSubmitError::Refused(TaskPilotRefusal::HumanCrew { .. })
        ),
        "{human_refused}"
    );
    let prep_human = prepare_explicit(&workspace_human, &human_task, None, false);
    assert_eq!(
        prep_human["excluded"],
        json!([{"task_id": human_task.id, "reason": "human_crew"}]),
        "{prep_human}"
    );

    // Unsupported status (`in_progress`) refuses `no-diff-expected`.
    workspace.own_substitute_workers();
    let in_progress_task = workspace.task("in-progress no-diff");
    tag(&workspace, &in_progress_task, "no-diff-expected");
    task::update_task_as_human(
        &workspace.runtime,
        &in_progress_task.id,
        TaskUpdateParams {
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .unwrap();
    let in_progress_refused = orbit_core::app::run::submit_explicit_task_pilot(
        &workspace.runtime,
        &in_progress_task.id,
        Some("operator"),
        JobRunTrigger::cli(),
    )
    .expect_err("in-progress task still refuses");
    assert!(
        matches!(
            in_progress_refused,
            TaskPilotSubmitError::Refused(TaskPilotRefusal::UnsupportedStatus { .. })
        ),
        "{in_progress_refused}"
    );

    // Live pilot run still refuses a duplicate submission for `no-diff-expected`.
    let active_task = workspace.task("active pilot no-diff");
    tag(&workspace, &active_task, "no-diff-expected");
    let live = orbit_core::app::run::submit_explicit_task_pilot(
        &workspace.runtime,
        &active_task.id,
        Some("operator"),
        JobRunTrigger::cli(),
    )
    .unwrap();
    let dup = orbit_core::app::run::submit_explicit_task_pilot(
        &workspace.runtime,
        &active_task.id,
        Some("operator"),
        JobRunTrigger::dashboard(),
    )
    .expect_err("live pilot run still blocks duplicate submission");
    assert!(
        matches!(
            dup,
            TaskPilotSubmitError::Refused(TaskPilotRefusal::PilotRunning { ref run_id, .. })
                if run_id == &live.run_id
        ),
        "{dup}"
    );
    let _ = orbit_core::app::run::cancel_job_run(&workspace.runtime, &live.run_id);

    // Live delivery run still refuses `no-diff-expected`.
    let ship_task = workspace.task("delivery running no-diff");
    tag(&workspace, &ship_task, "no-diff-expected");
    let ship_run = workspace
        .jobs
        .insert_job_run(
            "task_auto_pipeline",
            1,
            Utc::now(),
            Some(json!({"task_ids": [ship_task.id]})),
            None,
        )
        .unwrap();
    workspace
        .jobs
        .mark_job_run_running(&ship_run.run_id, Utc::now(), std::process::id())
        .unwrap();
    let delivery_refused = orbit_core::app::run::submit_explicit_task_pilot(
        &workspace.runtime,
        &ship_task.id,
        Some("operator"),
        JobRunTrigger::cli(),
    )
    .expect_err("delivery run still blocks no-diff-expected");
    assert!(
        matches!(
            delivery_refused,
            TaskPilotSubmitError::Refused(TaskPilotRefusal::DeliveryRunning { ref run_id, .. })
                if run_id == &ship_run.run_id
        ),
        "{delivery_refused}"
    );

    // Replica checkout still refuses `no-diff-expected` on non-owner.
    let ws_id = workspace.runtime.base().workspace_id().unwrap();
    let replica_runtime = orbit_core::composition::from_roots_with_binding(
        &workspace.runtime.base().global_root(),
        &workspace.repo.join(".orbit"),
        orbit_core::runtime::WorkspaceRuntimeBinding {
            logical_workspace_id: ws_id.clone(),
            task_partition_id: ws_id,
            owner_machine_id: Some("hm_owner0001".into()),
            checkout_role: Some(orbit_types::workspace::WorkspaceCheckoutRole::Replica),
            repo_root: workspace.repo.clone(),
            ship_mode: orbit_core::app::run::ShipMode::Local,
            base_branch: Some("main".into()),
        },
    )
    .unwrap();
    let replica_refused = orbit_core::app::run::submit_explicit_task_pilot(
        &replica_runtime,
        &ship_task.id,
        Some("operator"),
        JobRunTrigger::cli(),
    )
    .expect_err("replica checkout refuses no-diff-expected");
    assert!(
        matches!(
            replica_refused,
            TaskPilotSubmitError::Refused(TaskPilotRefusal::ReplicaCheckout { ref owner })
                if owner == "hm_owner0001"
        ),
        "{replica_refused}"
    );

    // Delivery & readiness semantics for `no-diff-expected` are preserved.
    let no_diff_gaps = readiness_gaps(
        ReadinessStage::Backlog,
        &["no-diff-expected".into()],
        &[],
        Some(TaskComplexity::Unassessed),
        TaskPilotState::Enabled,
    );
    assert!(no_diff_gaps.is_empty(), "{no_diff_gaps:?}");
    assert_eq!(work_class(&["no-diff-expected".into()]), NO_DIFF_WORK_CLASS);
}

/// Gaining a no-diff tag drops the hold and the warning the task carried.
fn gaining_a_no_diff_tag_clears_the_pilot_hold_and_warning() {
    let workspace = Workspace::new();
    let task = task_at_status(&workspace, TaskStatus::Proposed);
    assess_disposition(&workspace, &task, None, "host_operational");
    to_backlog(&workspace, &task);
    assert_admission(&workspace, &task, Some("host_operational_handoff"));
    hu(
        &workspace,
        &task,
        TaskUpdateParams {
            tags: Some(vec!["no-diff-expected".into()]),
            ..Default::default()
        },
    );
    assert_admission(&workspace, &task, None);

    let workspace = Workspace::new();
    let task = workspace.task("warned");
    apply_explicit_pilot_assessment(&workspace, &task, true);
    let warnings = |workspace: &Workspace| {
        let task = task::get_task(workspace.runtime.stored(), &task.id).unwrap();
        let comments = task::get_task_comments(workspace.runtime.stored(), &task.id).unwrap();
        orbit_core::app::task::task_pilot_warning_findings(
            workspace.runtime.stored(),
            &task,
            &comments,
            &|_| false,
        )
    };
    assert!(!warnings(&workspace).is_empty());
    tag(&workspace, &task, "no-diff-needed");
    assert!(warnings(&workspace).is_empty());
}

/// Decision re-pilot preflight wraps `TaskPilotSubmitError::Refused` as
/// `DecisionRefusalCode::AnswerNotApplicable` (classified `Expected`), while
/// propagating `TaskPilotSubmitError::Runtime` errors unchanged (so a store
/// fault stays `OrbitError::Store` and classifies as `Unexpected`).
fn decision_repilot_preflight_keeps_refusals_expected_and_propagates_runtime_errors() {
    // 1. Precondition refusal (`no-pilot`) still returns AnswerNotApplicable and
    //    classifies as Expected.
    let mut refused_ws = Workspace::new();
    refused_ws.install_pilot_job();
    refused_ws.own_substitute_workers();
    let refused_task = task::add_task(
        &refused_ws.runtime,
        TaskAddParams {
            title: "blocked no-pilot decision".into(),
            description: "Task opted out of piloting.".into(),
            tags: vec!["no-pilot".into()],
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap();
    let refused_req = raise_blocked_repilot_request(&refused_ws, &refused_task.id);
    let refused_err = task::answer_decision_request_as_human(
        &human_actor(&refused_ws),
        &refused_req.id,
        "1",
        None,
        "human:operator".into(),
        Some("cli".into()),
    )
    .unwrap_err();
    assert!(
        matches!(
            refused_err,
            OrbitError::DecisionRefused {
                code: DecisionRefusalCode::AnswerNotApplicable,
                ..
            }
        ),
        "expected AnswerNotApplicable for no-pilot refusal, got: {refused_err:?}"
    );
    assert_eq!(
        classify_failure(
            "orbit.task.block_triage",
            AuditEventStatus::Failure,
            Some(&refused_err.to_string()),
        ),
        FailureClass::Expected,
        "{refused_err}"
    );
    assert_eq!(
        task::get_task(refused_ws.runtime.stored(), &refused_task.id)
            .unwrap()
            .status,
        TaskStatus::Blocked
    );
    assert_eq!(
        task::get_decision_request(&refused_ws.runtime, &refused_req.id)
            .unwrap()
            .unwrap()
            .state,
        DecisionRequestState::Open
    );
    assert!(pilot_runs(&refused_ws).is_empty());

    // 2. A SQLite store fault during preflight propagates as `OrbitError::Store`
    //    instead of `AnswerNotApplicable`, and classifies as `Unexpected`.
    let mut fault_ws = Workspace::new();
    fault_ws.install_pilot_job();
    fault_ws.own_substitute_workers();
    let fault_task = task::add_task(
        &fault_ws.runtime,
        TaskAddParams {
            title: "blocked decision with store fault".into(),
            description: "Trigger store error in decision_pilot_preflight.".into(),
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap();
    let fault_req = raise_blocked_repilot_request(&fault_ws, &fault_task.id);
    let db =
        rusqlite::Connection::open(fault_ws.runtime.base().global_root().join("orbit.db")).unwrap();
    db.execute_batch(
        "PRAGMA legacy_alter_table = ON; ALTER TABLE job_runs RENAME TO job_runs_hidden;",
    )
    .unwrap();
    let store_err = task::answer_decision_request_as_human(
        &human_actor(&fault_ws),
        &fault_req.id,
        "1",
        None,
        "human:operator".into(),
        Some("cli".into()),
    )
    .unwrap_err();
    db.execute_batch(
        "PRAGMA legacy_alter_table = ON; ALTER TABLE job_runs_hidden RENAME TO job_runs;",
    )
    .unwrap();
    assert!(
        matches!(store_err, OrbitError::Store(_)),
        "expected OrbitError::Store to propagate unchanged, got: {store_err:?}"
    );
    assert_eq!(
        classify_failure(
            "orbit.task.block_triage",
            AuditEventStatus::Failure,
            Some(&store_err.to_string()),
        ),
        FailureClass::Unexpected,
        "{store_err}"
    );
    assert_eq!(
        task::get_task(fault_ws.runtime.stored(), &fault_task.id)
            .unwrap()
            .status,
        TaskStatus::Blocked
    );
    assert_eq!(
        task::get_decision_request(&fault_ws.runtime, &fault_req.id)
            .unwrap()
            .unwrap()
            .state,
        DecisionRequestState::Open
    );
    assert!(pilot_runs(&fault_ws).is_empty());
}

crate::scenario_table!(
    no_diff_exemption_scenarios,
    blocked_no_diff_decision_repilot_submits_once_and_handles_replay_and_failure,
    decision_repilot_preflight_keeps_refusals_expected_and_propagates_runtime_errors,
    task_pilot_routine_skips_tagged_tasks_and_downstream_preparation,
    unrelated_routine_respects_only_its_own_no_diff_filters,
    non_routine_triggers_pilot_no_diff_tasks_through_actual_selection,
    independent_protections_and_mixed_tags_hold,
    gaining_a_no_diff_tag_clears_the_pilot_hold_and_warning
);
