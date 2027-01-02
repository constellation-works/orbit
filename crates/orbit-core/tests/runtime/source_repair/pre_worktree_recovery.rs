//! ORB-44823 / PR #914 disposable-store regressions:
//! - Two-stage task-pilot freshness preflight in `source_repair` `inspect` and
//!   `submit` before any reservation, budget charge, status change, or worker.
//! - Supported explicit `review`-state repilot without discarding the candidate
//!   or weakening automatic/child pilot discovery bounds.
//! - Pre-worktree `worktree_setup` failure auto-restoring `review` +
//!   `completion_hold` instead of stranding `in-progress`.
//! - Explicit `source_repair` `action: "recover"` for already-stranded
//!   `in-progress` and `#914`-like returned-to-`review` states, plus fail-closed
//!   budget and post-worktree guards.

use chrono::Utc;
use orbit_core::adapter::tool_execution::run_tool_as_human;
use orbit_core::app::run::{
    finalize_job_run_with_reservation_cleanup, read_run_state, show_job_run_observed,
    submit_explicit_task_pilot, write_run_state,
};
use orbit_core::app::task::{self, TaskUpdateParams};
use orbit_engine::{Dispatch, RunLifecycle, TaskAutomationUpdate};
use orbit_store::contract::{
    JobRunStepParams, TaskHistoryUpdateParams, TaskReservationReleaseReason,
};
use orbit_types::task::{
    TaskComment, TaskDecision, TaskHistoryEntry, TaskHoldInput, TaskHoldText, TaskStatus,
};
use orbit_types::workflow::{
    COMPLETION_HELD_EVENT, CompletionHold, CompletionHoldField, JobRunState, JobRunTrigger,
    JobTargetType, PR_AUTO_FIX_BUDGET, SOURCE_REPAIR_LINKED, SOURCE_REPAIR_READMITTED,
    SOURCE_REPAIR_RESERVED, SourceRepairLink, current_completion_hold, source_repair_reservations,
};
use serde_json::{Value, json};

use super::completion_hold_continuity::configure_completion_hold_rules;
use super::failed_publication::escalated_completion_fixture;
use super::inline_publication::{rework, supported_incident};
use super::published_owner::{get_task, host, save_run};
use super::*;

/// Successful unmerged PR publication fixture matching RB-28 / ORB-44823 (#914):
/// `source.state = Success`, task in `review`, no kept-inline spec freeze so
/// RB-28 criteria edits are permitted and must be caught by pilot preflight.
fn successful_review_publication() -> Fixture {
    let (mut f, _, _) = escalated_completion_fixture();
    let mut state = read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    state.failure_activity_checkpoint = None;
    write_run_state(f.runtime.stored(), &f.source.run_id, &state).unwrap();
    f.source.state = JobRunState::Success;
    save_run(&f, &f.source);
    let forge = super::escalated_publication::green_forge(&mut f);
    forge.set(&f.head, &["help-entrypoint"], &[], &[]);
    host(&f)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Review),
                ..Default::default()
            },
        )
        .unwrap();
    f
}

fn snapshot(f: &Fixture) -> Value {
    json!({
        "task": get_task(f, &f.task),
        "history": task::get_task_history(f.runtime.stored(), &f.task).unwrap(),
        "runs": orbit_core::app::run::job_history(&f.runtime, "task_pr_pipeline").unwrap(),
        "source": read_run_state(f.runtime.stored(), &f.source.run_id).unwrap(),
        "refs": git(&f.repo, &["ls-remote", "origin"]),
    })
}

pub(super) fn canon_security_hold(run_id: &str) -> CompletionHold {
    CompletionHold {
        rule: "canon-security-paths".into(),
        field: CompletionHoldField::Paths,
        pattern: "source.txt".into(),
        matched: "source.txt".into(),
        matched_task_id: None,
        run_id: run_id.into(),
    }
}

pub(super) fn seed_completion_hold_and_explicit_hold(f: &Fixture, hold: &CompletionHold) {
    let at = Utc::now();
    let entry = TaskHistoryEntry::new(at, "system", COMPLETION_HELD_EVENT)
        .with_note(Some(hold.summary()))
        .with_decision(Some(TaskDecision::CompletionHeld(hold.clone())));
    host(f)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                append_history: vec![entry],
                ..Default::default()
            },
        )
        .unwrap();
    task::update_task_as_human(
        &f.runtime,
        &f.task,
        TaskUpdateParams {
            hold: Some(TaskHoldInput::Set(TaskHoldText {
                reason: "Security review hold on #914".into(),
                until: "Independent review sign-off".into(),
            })),
            ..Default::default()
        },
        "operator".into(),
    )
    .unwrap();
}

fn seed_fresh_pilot_receipt(f: &Fixture, op_id: &str) {
    let task = get_task(f, &f.task);
    let req_digest = orbit_common::security::release::sha256_hex(
        json!([task.description.trim(), task.acceptance_criteria])
            .to_string()
            .as_bytes(),
    );
    let audit = json!({
        "assessment": {
            "disposition": "selectors",
            "context_files_after": ["file:source.txt"],
            "utility_warnings": [],
            "duplicate_of": null,
            "already_landed": null,
        },
        "pilot_feasibility_rules": orbit_core::test_support::pilot_feasibility_rules_digest(),
        "assessed_requirements": req_digest,
    });
    let at = Utc::now();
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
    .update_task_history(
        &f.task,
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
    )
    .unwrap();
}

fn explicit_prepare_and_apply_pilot(f: &Fixture) -> Value {
    let prepared = host(f)
        .run_deterministic(
            "prepare_task_pilot",
            &json!({}),
            &json!({
                "workspace_path": f.repo,
                "base_branch": "main",
                "task_ids": [f.task],
            }),
            Default::default(),
        )
        .unwrap();
    let selected = prepared["task_ids"].as_array().unwrap();
    assert_eq!(
        selected,
        &[json!(f.task)],
        "review task must be selected: {prepared}"
    );
    let current = get_task(f, &f.task);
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
                    "task_ids": [f.task],
                    "observed_revision": revision,
                    "observed_tree": tree,
                    "tasks": [{
                        "task_id": f.task,
                        "context_files_before": current.context_files,
                        "context_files_after": ["file:source.txt"],
                        "disposition": "selectors",
                        "recommended_crew": "fixture",
                        "recommended_complexity": "medium",
                        "confidence": "high",
                        "assessment_rationale": "source.txt contains the published repair scope.",
                        "validation_approach": "Run workspace validation commands.",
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

fn record_failed_pre_worktree_step(f: &Fixture, repair_run_id: &str) {
    let now = Utc::now();
    host(f)
        .complete_job_run_step(
            repair_run_id,
            &JobRunStepParams {
                step_index: 0,
                target_type: JobTargetType::Activity,
                target_id: "worktree".into(),
                state: JobRunState::Failed,
                started_at: now,
                finished_at: now,
                duration_ms: Some(1),
                exit_code: Some(1),
                lock_wait_ms: None,
                agent_response_json: None,
                error_code: Some("pilot_assessment_stale".into()),
                error_message: Some("pilot assessment is stale at worktree_setup".into()),
            },
        )
        .unwrap();
    if let Some(mut state) = read_run_state(f.runtime.stored(), repair_run_id).unwrap() {
        state.record_step(
            0,
            JobRunState::Failed,
            None,
            Some(json!("pilot assessment is stale")),
        );
        let snapshot_path = f
            .runtime
            .base()
            .paths()
            .job_runs_dir
            .join(format!("{repair_run_id}.job.yaml"));
        let routes_handoff = std::fs::read_to_string(snapshot_path)
            .ok()
            .is_some_and(|yaml| yaml.contains("failure_activity: pr_failure_handoff"));
        if routes_handoff {
            state.record_failure_activity(
                "pr_failure_handoff".into(),
                "worktree".into(),
                json!({
                    "phase": "failure_handoff",
                    "decision": "no_candidate",
                    "failed_step_id": "worktree",
                    "task_id": f.task,
                    "handoff_run_id": repair_run_id,
                }),
            );
        }
        write_run_state(f.runtime.stored(), repair_run_id, &state).unwrap();
    }
}

fn mark_run_failed_pre_worktree(f: &Fixture, repair_run_id: &str) {
    record_failed_pre_worktree_step(f, repair_run_id);
    let mut run = show_job_run_observed(f.runtime.stored(), repair_run_id).unwrap();
    run.state = JobRunState::Failed;
    run.pid = None;
    run.finished_at = Some(Utc::now());
    save_run(f, &run);
}

fn stale_pilot_preflight_refuses_before_reservation_and_review_repilot_recovers() {
    let f = successful_review_publication();
    let hold = canon_security_hold(&f.source.run_id);
    seed_completion_hold_and_explicit_hold(&f, &hold);
    seed_fresh_pilot_receipt(&f, "pilot-op-initial");

    // Stage 1: RB-28 criteria edit stales pilot; `inspect` refuses before returning a binding.
    task::update_task_as_human(
        &f.runtime,
        &f.task,
        TaskUpdateParams {
            acceptance_criteria: Some(vec!["Updated RB-28 criterion requiring fresh pilot".into()]),
            ..Default::default()
        },
        "operator".into(),
    )
    .unwrap();
    let before_inspect = snapshot(&f);
    let inspect_err = run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        f.request("inspect"),
    )
    .unwrap_err()
    .to_string();
    assert!(
        inspect_err.contains("pilot") || inspect_err.contains("stale"),
        "inspect must refuse stale pilot with actionable guidance: {inspect_err}"
    );
    assert_eq!(
        snapshot(&f),
        before_inspect,
        "inspect refusal must write nothing"
    );

    // Stage 2: two-stage race — fresh pilot passes `inspect`, then criteria edit precedes `submit`.
    let applied_first = explicit_prepare_and_apply_pilot(&f);
    assert_eq!(applied_first["applied_count"], 1, "{applied_first}");
    let request = rework(&f);
    task::update_task_as_human(
        &f.runtime,
        &f.task,
        TaskUpdateParams {
            acceptance_criteria: Some(vec![
                "Criteria edited AFTER inspect and BEFORE submit".into(),
            ]),
            ..Default::default()
        },
        "operator".into(),
    )
    .unwrap();
    let before_submit = snapshot(&f);
    let submit_err = run_tool_as_human(&f.runtime, "orbit.workflow.run.resume", request)
        .unwrap_err()
        .to_string();
    assert!(
        submit_err.contains("pilot") || submit_err.contains("stale"),
        "submit must refuse stale pilot before reserving: {submit_err}"
    );
    assert_eq!(
        snapshot(&f),
        before_submit,
        "stale pilot submit refusal must write zero reservations, budget charges, status changes, or runs"
    );

    // Automatic discovery remains strictly Proposed | Backlog (must exclude Review).
    let auto_prepared = host(&f)
        .run_deterministic(
            "prepare_task_pilot",
            &json!({}),
            &json!({"workspace_path": f.repo, "base_branch": "main"}),
            Default::default(),
        )
        .unwrap();
    assert!(
        auto_prepared["task_ids"]
            .as_array()
            .unwrap()
            .iter()
            .all(|id| id != &json!(f.task)),
        "automatic task-pilot discovery must keep excluding review tasks: {auto_prepared}"
    );

    // Explicit review-state repilot succeeds without discarding candidate, requeuing, or no-pilot.
    std::fs::write(
        f._root
            .path()
            .join("global/resources/jobs/task_pilot_pipeline.yaml"),
        include_str!("../../../assets/jobs/task_pilot_pipeline.yaml"),
    )
    .unwrap();
    let submitted_pilot =
        submit_explicit_task_pilot(&f.runtime, &f.task, Some("operator"), JobRunTrigger::cli())
            .unwrap();
    f.wait(&submitted_pilot.run_id);
    // Mark that stub pilot run terminal so explicit apply runs cleanly in this fixture.
    let mut pilot_run = show_job_run_observed(f.runtime.stored(), &submitted_pilot.run_id).unwrap();
    pilot_run.state = JobRunState::Success;
    pilot_run.pid = None;
    pilot_run.finished_at = Some(Utc::now());
    save_run(&f, &pilot_run);

    let applied = explicit_prepare_and_apply_pilot(&f);
    assert_eq!(applied["applied_count"], 1, "{applied}");
    let after_repilot = get_task(&f, &f.task);
    assert_eq!(after_repilot.status, TaskStatus::Review);
    assert!(
        after_repilot.hold.is_some(),
        "explicit hold must be preserved"
    );
    assert_eq!(after_repilot.github_pr_number(), Some("17"));
    assert_eq!(
        after_repilot.job_run_id.as_deref(),
        Some(f.source.run_id.as_str())
    );
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(
        current_completion_hold(after_repilot.status, &history),
        Some(&hold),
        "review-state repilot must preserve current completion_hold"
    );

    // Now inspect + submit succeeds cleanly as attempt 1 of 3 with zero wasted reservations!
    let fresh_request = rework(&f);
    let admitted =
        run_tool_as_human(&f.runtime, "orbit.workflow.run.resume", fresh_request).unwrap();
    assert_eq!(admitted["completion"], "review", "{admitted}");
    let history_after = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    let reservations = source_repair_reservations(&history_after).unwrap();
    assert_eq!(
        reservations.len(),
        1,
        "zero wasted reservations before repilot"
    );
    assert_eq!(reservations[0].attempt, 1);
    assert_eq!(
        reservations[0].preserved_completion_hold.as_ref(),
        Some(&hold)
    );
    f.wait(admitted["run_id"].as_str().unwrap());
}

fn pre_worktree_failure_auto_restores_review_and_completion_hold_instead_of_stranding() {
    assert_pre_worktree_stop_restores_review(JobRunState::Failed, false);
}

/// An interrupted run whose task is coupled only by its source-repair link
/// returns to review as a failed one does, and charges nothing more.
fn interrupted_pre_worktree_run_returns_to_review_with_its_hold_and_budget() {
    assert_pre_worktree_stop_restores_review(JobRunState::Interrupted, false);
}

/// A repair that stopped before its worktree resolved nothing, and nothing
/// reads whether the pull request still shows the reserved head. A base that
/// has moved so that the reserved head matches no rule keeps the prior hold.
fn pre_worktree_stop_keeps_the_prior_hold_when_the_reserved_head_matches_no_rule() {
    for state in [
        JobRunState::Failed,
        JobRunState::Timeout,
        JobRunState::Cancelled,
        JobRunState::Interrupted,
    ] {
        assert_pre_worktree_stop_restores_review(state, true);
    }
}

fn assert_pre_worktree_stop_restores_review(state: JobRunState, base_moved: bool) {
    let (mut f, _, _) = supported_incident();
    if base_moved {
        configure_completion_hold_rules(
            &mut f,
            "[[completion.hold]]\nname = \"canon-security-paths\"\npaths = [\"source.txt\"]\n",
        );
    }
    let hold = canon_security_hold(&f.source.run_id);
    seed_completion_hold_and_explicit_hold(&f, &hold);

    let admitted = run_tool_as_human(&f.runtime, "orbit.workflow.run.resume", rework(&f)).unwrap();
    let repair_run_id = admitted["run_id"].as_str().unwrap().to_string();
    f.start_actions(&repair_run_id);

    // While in-progress pre-worktree, pending `completion_hold` is exposed on the task.
    let in_flight = get_task(&f, &f.task);
    assert_eq!(in_flight.status, TaskStatus::InProgress);
    assert_eq!(
        in_flight.job_run_id.as_deref(),
        Some(f.source.run_id.as_str()),
        "worktree_setup never ran, so task.job_run_id still names original publisher"
    );
    let in_flight_show =
        run_tool_as_human(&f.runtime, "orbit.task.show", json!({"id": f.task})).unwrap();
    assert_eq!(
        in_flight_show["completion_hold"]["rule"], "canon-security-paths",
        "pending completion_hold must be exposed during in-progress source_repair: {in_flight_show}"
    );

    let charged =
        source_repair_reservations(&task::get_task_history(f.runtime.stored(), &f.task).unwrap())
            .unwrap()
            .len();
    assert_eq!(charged, 1);

    if base_moved {
        // The base now holds the reserved head, so its diff matches no rule.
        for base in ["refs/heads/main", "refs/remotes/origin/main"] {
            git(&f.repo, &["update-ref", base, &f.head]);
        }
    }

    // Simulate pre-worktree worktree_setup failure while live, then finalize the run.
    record_failed_pre_worktree_step(&f, &repair_run_id);
    finalize_job_run_with_reservation_cleanup(
        &f.runtime,
        &repair_run_id,
        state,
        Utc::now(),
        Some(1),
        TaskReservationReleaseReason::RunTerminal,
    )
    .unwrap();

    // Task must automatically return to Review with completion_hold and explicit hold preserved.
    let restored = get_task(&f, &f.task);
    assert_eq!(
        restored.status,
        TaskStatus::Review,
        "a {state} pre-worktree run must not strand the task in-progress"
    );
    assert!(restored.hold.is_some(), "explicit hold must stay intact");
    let reservations =
        source_repair_reservations(&task::get_task_history(f.runtime.stored(), &f.task).unwrap())
            .unwrap();
    assert_eq!(reservations.len(), charged, "the stop must charge nothing");
    assert_eq!(reservations[0].attempt, 1);
    assert_eq!(restored.github_pr_number(), Some("17"));
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(
        current_completion_hold(restored.status, &history),
        Some(&hold),
        "standing completion_hold must be restored atomically on return to review"
    );
    let held_count = history
        .iter()
        .filter(|entry| entry.event == COMPLETION_HELD_EVENT)
        .count();
    assert_eq!(held_count, 2, "original evidence + one restored entry");

    // Replaying finalization produces zero duplicate completion_held decisions.
    finalize_job_run_with_reservation_cleanup(
        &f.runtime,
        &repair_run_id,
        state,
        Utc::now(),
        Some(1),
        TaskReservationReleaseReason::RunTerminal,
    )
    .unwrap();
    let history_replay = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(
        history_replay
            .iter()
            .filter(|entry| entry.event == COMPLETION_HELD_EVENT)
            .count(),
        held_count,
        "finalization replay must not duplicate completion_held"
    );
}

/// Seed an exact legacy pre-worktree failed `source_repair` attempt (as
/// produced by an older Orbit binary before automatic pre-worktree restoration)
/// so `action: "recover"` can be tested on both the `#914` returned-to-review
/// state (`returned_to_review = true`) and the stranded `in-progress` state
/// (`returned_to_review = false`).
pub(super) fn seed_legacy_pre_worktree_failed_repair(
    f: &Fixture,
    request_key: &str,
    attempt: u32,
    returned_to_review: bool,
) -> String {
    let inspect = run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        f.request("inspect"),
    )
    .unwrap();
    let binding: orbit_types::workflow::SourceRepairBinding =
        serde_json::from_value(inspect["binding"].clone()).unwrap();
    let review: orbit_types::workflow::ReviewAdmission =
        serde_json::from_value(inspect["review"].clone()).unwrap();
    let admission = orbit_types::workflow::SourceRepairAdmission {
        request_key: request_key.into(),
        binding,
        diagnosis: "Legacy pre-worktree failed repair attempt".into(),
        unmet_acceptance: Some("RB-28 criterion unmet on published head".into()),
        policy_digest: inspect["policy_digest"].as_str().map(ToOwned::to_owned),
        authorized_by: f
            .runtime
            .base()
            .actor()
            .resolve_write_label(None, None)
            .unwrap(),
        authorizer_provenance: "operator-override".into(),
        authorized_at: Utc::now(),
        attempt,
        review,
        preserved_completion_hold: None,
    };
    let run_id = format!("jrun-legacy-prewt-{attempt}");
    let created_at = Utc::now();
    let run = orbit_types::workflow::JobRun {
        run_id: run_id.clone(),
        job_id: orbit_types::workflow::TASK_PR_PIPELINE_JOB.into(),
        state: JobRunState::Failed,
        created_at,
        started_at: Some(created_at),
        finished_at: Some(created_at),
        duration_ms: Some(1),
        attempt: f.source.attempt.saturating_add(attempt),
        retry_source_run_id: Some(f.source.run_id.clone()),
        pid: None,
        pid_start_time: None,
        executed_on: Some(orbit_types::task::ExecutionLocation {
            machine_id: "hm_fixture".into(),
            machine_name: None,
        }),
        input: Some(json!({
            "task_ids": [f.task],
            "base_branch": "main",
            "base_sync": "remote",
            "completion": "review",
            "auto_fix": false,
            orbit_types::workflow::REVIEW_ADMISSION_KEY: admission.review,
            orbit_types::workflow::SOURCE_REPAIR_KEY: admission,
        })),
        steps: Vec::new(),
        ..f.source.clone()
    };
    save_run(f, &run);
    let state = orbit_types::workflow::PipelineState::new(
        run_id.clone(),
        orbit_types::workflow::TASK_PR_PIPELINE_JOB.into(),
        run.input.clone().unwrap(),
    );
    write_run_state(f.runtime.stored(), &run_id, &state).unwrap();
    record_failed_pre_worktree_step(f, &run_id);

    let link = SourceRepairLink {
        request_key: request_key.into(),
        run_id: run_id.clone(),
    };
    if returned_to_review {
        let entries = vec![
            TaskHistoryEntry::new(created_at, "system", SOURCE_REPAIR_RESERVED)
                .with_note(Some(serde_json::to_string(&admission).unwrap()))
                .with_decision(Some(TaskDecision::SourceRepairReserved(Box::new(
                    admission,
                )))),
            TaskHistoryEntry::new(created_at, "system", SOURCE_REPAIR_READMITTED)
                .with_status_change(Some(TaskStatus::Review), Some(TaskStatus::InProgress))
                .with_note(Some(format!(
                    "operator source repair request {request_key}; source={}; completion=review",
                    f.source.run_id
                ))),
            TaskHistoryEntry::new(created_at, "system", SOURCE_REPAIR_LINKED)
                .with_note(Some(serde_json::to_string(&link).unwrap()))
                .with_decision(Some(TaskDecision::SourceRepairLinked(link))),
            TaskHistoryEntry::new(created_at, "operator", "status_changed")
                .with_status_change(Some(TaskStatus::InProgress), Some(TaskStatus::Review)),
        ];
        host(f)
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    append_history: entries,
                    ..Default::default()
                },
            )
            .unwrap();
    } else {
        host(f)
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::InProgress),
                    expected_status: Some(TaskStatus::Review),
                    status_event: Some(SOURCE_REPAIR_READMITTED.into()),
                    status_note: Some(format!(
                        "operator source repair request {request_key}; source={}; completion=review",
                        f.source.run_id
                    )),
                    append_history: vec![
                        TaskHistoryEntry::new(created_at, "system", SOURCE_REPAIR_RESERVED)
                            .with_note(Some(serde_json::to_string(&admission).unwrap()))
                            .with_decision(Some(TaskDecision::SourceRepairReserved(Box::new(
                                admission,
                            )))),
                    ],
                    ..Default::default()
                },
            )
            .unwrap();
        host(f)
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    append_history: vec![
                        TaskHistoryEntry::new(created_at, "system", SOURCE_REPAIR_LINKED)
                            .with_note(Some(serde_json::to_string(&link).unwrap()))
                            .with_decision(Some(TaskDecision::SourceRepairLinked(link))),
                    ],
                    ..Default::default()
                },
            )
            .unwrap();
    }
    run_id
}

fn recover_914_and_stranded_states_with_budget_and_post_worktree_guards() {
    // Subcase A: Exact #914 state (manually returned to review, explicit hold, original
    // completion_held in history, current hold == null, prior pre-worktree failed repair),
    // plus retry attempt 2 & 3 and budget exhaustion on attempt 4.
    {
        let (f, _, _) = supported_incident();
        let hold = canon_security_hold(&f.source.run_id);
        seed_completion_hold_and_explicit_hold(&f, &hold);
        let _repair1 = seed_legacy_pre_worktree_failed_repair(&f, "repair-legacy-1", 1, true);
        let history_914 = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        assert_eq!(
            current_completion_hold(TaskStatus::Review, &history_914),
            None,
            "precondition: legacy manual return to review cleared current completion_hold"
        );

        // Explicit `source_repair` `recover` restores current_completion_hold cleanly.
        let recovered = run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            f.request("recover"),
        )
        .unwrap();
        assert_eq!(recovered["status"], "review", "{recovered}");
        assert_eq!(recovered["completion_hold_restored"], true, "{recovered}");
        assert_eq!(
            recovered["completion_hold"]["rule"], "canon-security-paths",
            "{recovered}"
        );
        let after_recover = get_task(&f, &f.task);
        assert!(after_recover.hold.is_some());
        assert_eq!(after_recover.github_pr_number(), Some("17"));
        let history_after = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        let held_after_first = history_after
            .iter()
            .filter(|e| e.event == COMPLETION_HELD_EVENT)
            .count();

        // Replay of `recover` is idempotent: zero duplicate decisions, zero extra budget charges.
        let recovered_again = run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            f.request("recover"),
        )
        .unwrap();
        assert_eq!(recovered_again["completion_hold_restored"], false);
        assert_eq!(
            task::get_task_history(f.runtime.stored(), &f.task)
                .unwrap()
                .iter()
                .filter(|e| e.event == COMPLETION_HELD_EVENT)
                .count(),
            held_after_first
        );

        // Fresh request_key retries on same PR & head as attempt 2 of 3 (R1 stays charged!).
        let mut req2 = rework(&f);
        req2["source_repair"]["request_key"] = json!("repair-pre-worktree-2");
        let admitted2 = run_tool_as_human(&f.runtime, "orbit.workflow.run.resume", req2).unwrap();
        let repair2 = admitted2["run_id"].as_str().unwrap().to_string();
        f.wait(&repair2);
        mark_run_failed_pre_worktree(&f, &repair2);

        // Attempt 3/3 succeeds on `f`, then attempt 4 is refused (budget never resets).
        let mut req3 = rework(&f);
        req3["source_repair"]["request_key"] = json!("repair-pre-worktree-3");
        let admitted3 = run_tool_as_human(&f.runtime, "orbit.workflow.run.resume", req3).unwrap();
        let repair3 = admitted3["run_id"].as_str().unwrap().to_string();
        f.wait(&repair3);
        mark_run_failed_pre_worktree(&f, &repair3);
        let reservations = source_repair_reservations(
            &task::get_task_history(f.runtime.stored(), &f.task).unwrap(),
        )
        .unwrap();
        assert_eq!(reservations.len(), PR_AUTO_FIX_BUDGET as usize);

        let mut req4 = rework(&f);
        req4["source_repair"]["request_key"] = json!("repair-pre-worktree-4");
        let budget_err = run_tool_as_human(&f.runtime, "orbit.workflow.run.resume", req4)
            .unwrap_err()
            .to_string();
        assert!(
            budget_err.contains("budget exhausted"),
            "shared repair budget must never reset: {budget_err}"
        );
    }

    // Subcase B: Already-stranded `in-progress` state (simulating legacy pre-fix crash) ->
    // `recover` restores `review` + `completion_hold`.
    {
        let (f_stranded, _, _) = supported_incident();
        let hold_stranded = canon_security_hold(&f_stranded.source.run_id);
        seed_completion_hold_and_explicit_hold(&f_stranded, &hold_stranded);
        let _legacy_stranded =
            seed_legacy_pre_worktree_failed_repair(&f_stranded, "repair-stranded-1", 1, false);
        assert_eq!(
            get_task(&f_stranded, &f_stranded.task).status,
            TaskStatus::InProgress
        );
        let recovered_stranded = run_tool_as_human(
            &f_stranded.runtime,
            "orbit.workflow.run.resume",
            f_stranded.request("recover"),
        )
        .unwrap();
        assert_eq!(
            recovered_stranded["status"], "review",
            "{recovered_stranded}"
        );
        assert_eq!(recovered_stranded["status_restored"], true);
        assert_eq!(recovered_stranded["completion_hold_restored"], true);
        assert_eq!(
            get_task(&f_stranded, &f_stranded.task).status,
            TaskStatus::Review
        );
        let stranded_history =
            task::get_task_history(f_stranded.runtime.stored(), &f_stranded.task).unwrap();
        assert_eq!(
            current_completion_hold(TaskStatus::Review, &stranded_history),
            Some(&hold_stranded)
        );
    }

    // Subcase C: Repair runs that created a worktree checkpoint stay refused on same head.
    {
        let (f2, _, _) = supported_incident();
        let initial_req = rework(&f2);
        let admitted_post = run_tool_as_human(
            &f2.runtime,
            "orbit.workflow.run.resume",
            initial_req.clone(),
        )
        .unwrap();
        let repair_post = admitted_post["run_id"].as_str().unwrap().to_string();
        f2.wait(&repair_post);
        mark_run_failed_pre_worktree(&f2, &repair_post);
        let mut state = read_run_state(f2.runtime.stored(), &repair_post)
            .unwrap()
            .unwrap();
        state.record_pipeline_output("worktree", json!({"job_run_id": repair_post}));
        write_run_state(f2.runtime.stored(), &repair_post, &state).unwrap();
        host(&f2)
            .apply_task_automation_update(
                &f2.task,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::Review),
                    ..Default::default()
                },
            )
            .unwrap();
        // Both fresh inspect AND a fresh request_key submit must refuse the post-worktree failure.
        let inspect_post_err = run_tool_as_human(
            &f2.runtime,
            "orbit.workflow.run.resume",
            f2.request("inspect"),
        )
        .unwrap_err()
        .to_string();
        assert!(
            inspect_post_err.contains("newer failed execution")
                || inspect_post_err.contains("worktree"),
            "post-worktree failed repair must refuse inspect: {inspect_post_err}"
        );
        let mut retry_post = initial_req;
        retry_post["source_repair"]["request_key"] = json!("repair-after-worktree-2");
        let post_err = run_tool_as_human(&f2.runtime, "orbit.workflow.run.resume", retry_post)
            .unwrap_err()
            .to_string();
        assert!(
            post_err.contains("already has a repair reservation") || post_err.contains("newer"),
            "post-worktree failed repair must stay refused on same head: {post_err}"
        );
        // Verify `source_repair_linked` stayed intact and unmodified.
        let links: Vec<_> = task::get_task_history(f2.runtime.stored(), &f2.task)
            .unwrap()
            .into_iter()
            .filter(|e| e.event == SOURCE_REPAIR_LINKED)
            .filter_map(|e| SourceRepairLink::from_history_entry(&e).ok())
            .collect();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].run_id, repair_post);
    }
}

fn admit_held_handback_repair(f: &Fixture, handback_run_id: &str, request_key: &str) -> String {
    let inspected = run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        super::held_publication::handback_request(f, handback_run_id, "inspect"),
    )
    .unwrap();
    assert_eq!(inspected["binding"]["source_run_id"], handback_run_id);
    let mut submit = super::held_publication::handback_request(f, handback_run_id, "submit");
    submit["source_repair"]["binding"] = inspected["binding"].clone();
    submit["source_repair"]["request_key"] = json!(request_key);
    submit["source_repair"]["diagnosis"] = json!("Repair the held hand-back's published head.");
    let admitted = run_tool_as_human(&f.runtime, "orbit.workflow.run.resume", submit).unwrap();
    admitted["run_id"].as_str().unwrap().to_string()
}

/// When a held completion-retry successor is repaired while `task.job_run_id`
/// remains bound to the original publisher, stopping before `worktree_setup`
/// in any terminal stop state must couple the task and restore `review` with
/// its standing `completion_hold`.
fn held_retry_pre_worktree_stop_restores_review_and_hold_when_owner_differs_from_source() {
    for state in [
        JobRunState::Failed,
        JobRunState::Timeout,
        JobRunState::Cancelled,
        JobRunState::Interrupted,
    ] {
        let (f, handback) = super::held_publication::owner_held_with_handback_held();
        let hold = canon_security_hold(&f.source.run_id);
        seed_completion_hold_and_explicit_hold(&f, &hold);

        let repair_run_id = admit_held_handback_repair(&f, &handback.run_id, "handback-prewt-1");
        f.start_actions(&repair_run_id);

        let in_flight = get_task(&f, &f.task);
        assert_eq!(in_flight.status, TaskStatus::InProgress);
        assert_eq!(
            in_flight.job_run_id.as_deref(),
            Some(f.source.run_id.as_str()),
            "task.job_run_id remains bound to the original publisher"
        );
        assert_ne!(
            in_flight.job_run_id.as_deref(),
            Some(handback.run_id.as_str())
        );

        record_failed_pre_worktree_step(&f, &repair_run_id);
        finalize_job_run_with_reservation_cleanup(
            &f.runtime,
            &repair_run_id,
            state,
            Utc::now(),
            Some(1),
            TaskReservationReleaseReason::RunTerminal,
        )
        .unwrap();

        let restored = get_task(&f, &f.task);
        assert_eq!(
            restored.status,
            TaskStatus::Review,
            "a {state} held-retry pre-worktree stop must not strand the task in-progress"
        );
        assert!(restored.hold.is_some(), "explicit hold must stay intact");
        let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        assert_eq!(
            current_completion_hold(restored.status, &history),
            Some(&hold),
            "standing completion_hold must survive held-retry pre-worktree {state}"
        );
    }
}

/// Non-review readmission (from `blocked`) on a held completion-retry lineage
/// must apply the failure transition (`blocked`) rather than stranding the task
/// `in-progress`.
fn held_retry_non_review_pre_worktree_stop_blocks_instead_of_stranding() {
    let (f, handback) = super::held_publication::owner_held_with_handback_held();
    host(&f)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Blocked),
                ..Default::default()
            },
        )
        .unwrap();
    let repair_run_id = admit_held_handback_repair(&f, &handback.run_id, "handback-blocked-1");
    f.start_actions(&repair_run_id);
    assert_eq!(
        get_task(&f, &f.task).job_run_id.as_deref(),
        Some(f.source.run_id.as_str())
    );

    record_failed_pre_worktree_step(&f, &repair_run_id);
    finalize_job_run_with_reservation_cleanup(
        &f.runtime,
        &repair_run_id,
        JobRunState::Failed,
        Utc::now(),
        Some(1),
        TaskReservationReleaseReason::RunTerminal,
    )
    .unwrap();

    let restored = get_task(&f, &f.task);
    assert_eq!(
        restored.status,
        TaskStatus::Blocked,
        "non-review held-retry pre-worktree failure must block instead of stranding in-progress"
    );
}

/// Superseded publication lineage where `task.job_run_id` points to a stopped
/// post-worktree successor while `binding.source_run_id` names the original
/// publisher must couple on pre-worktree stop and restore `review` with its
/// `completion_hold`.
fn superseded_successor_pre_worktree_stop_restores_review_and_hold() {
    let mut f = Fixture::new();
    super::published_owner::publication(&mut f);
    super::published_owner::requeue(&mut f);
    let (successor, _) = super::failed_successors::failed_pre_adoption(&f, true);
    assert_eq!(
        get_task(&f, &f.task).job_run_id.as_deref(),
        Some(successor.run_id.as_str())
    );
    assert_ne!(successor.run_id, f.source.run_id);

    host(&f)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Review),
                ..Default::default()
            },
        )
        .unwrap();
    let hold = canon_security_hold(&f.source.run_id);
    seed_completion_hold_and_explicit_hold(&f, &hold);

    let binding = f.inspect();
    assert_eq!(binding["source_run_id"], f.source.run_id);
    assert_eq!(binding["superseded"]["run_id"], successor.run_id);
    let admitted =
        run_tool_as_human(&f.runtime, "orbit.workflow.run.resume", f.submit(binding)).unwrap();
    let repair_run_id = admitted["run_id"].as_str().unwrap().to_string();
    f.start_actions(&repair_run_id);

    let in_flight = get_task(&f, &f.task);
    assert_eq!(in_flight.status, TaskStatus::InProgress);
    assert_eq!(
        in_flight.job_run_id.as_deref(),
        Some(successor.run_id.as_str())
    );

    record_failed_pre_worktree_step(&f, &repair_run_id);
    finalize_job_run_with_reservation_cleanup(
        &f.runtime,
        &repair_run_id,
        JobRunState::Cancelled,
        Utc::now(),
        Some(1),
        TaskReservationReleaseReason::RunTerminal,
    )
    .unwrap();

    let restored = get_task(&f, &f.task);
    assert_eq!(
        restored.status,
        TaskStatus::Review,
        "superseded pre-worktree stop must restore review instead of stranding in-progress"
    );
    assert!(restored.hold.is_some());
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(
        current_completion_hold(restored.status, &history),
        Some(&hold)
    );
}

/// Negative coupling guards:
/// - A `SOURCE_REPAIR_LINKED` entry recorded BEFORE the latest
///   `SOURCE_REPAIR_READMITTED` transition must not couple when no link exists
///   after that readmission.
/// - A task rebound to an unrelated `job_run_id` outside the repair's lineage
///   must not couple.
/// - A stopped run whose `retry_source_run_id` disagrees with the reservation's
///   `binding.source_run_id` must not couple.
fn pre_readmission_link_and_unrelated_owner_do_not_couple_repair_run() {
    // Subcase A: pre-readmission link only (no link after latest readmission).
    {
        let (f, handback) = super::held_publication::owner_held_with_handback_held();
        let inspected = run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            super::held_publication::handback_request(&f, &handback.run_id, "inspect"),
        )
        .unwrap();
        let binding: orbit_types::workflow::SourceRepairBinding =
            serde_json::from_value(inspected["binding"].clone()).unwrap();
        let review: orbit_types::workflow::ReviewAdmission =
            serde_json::from_value(inspected["review"].clone()).unwrap();
        let admission = orbit_types::workflow::SourceRepairAdmission {
            request_key: "stale-pre-readmit".into(),
            binding,
            diagnosis: "Prior repair link before new readmission".into(),
            unmet_acceptance: None,
            policy_digest: inspected["policy_digest"].as_str().map(ToOwned::to_owned),
            authorized_by: "operator".into(),
            authorizer_provenance: "operator-override".into(),
            authorized_at: Utc::now(),
            attempt: 1,
            review,
            preserved_completion_hold: None,
        };
        let old_run_id = "jrun-pre-readmit-stale".to_string();
        let created_at = Utc::now();
        let old_run = orbit_types::workflow::JobRun {
            run_id: old_run_id.clone(),
            job_id: orbit_types::workflow::TASK_PR_PIPELINE_JOB.into(),
            state: JobRunState::Running,
            created_at,
            started_at: Some(created_at),
            finished_at: None,
            duration_ms: None,
            attempt: handback.attempt.saturating_add(1),
            retry_source_run_id: Some(handback.run_id.clone()),
            pid: None,
            pid_start_time: None,
            executed_on: Some(orbit_types::task::ExecutionLocation {
                machine_id: "hm_fixture".into(),
                machine_name: None,
            }),
            input: Some(json!({
                "task_ids": [f.task],
                "base_branch": "main",
                "base_sync": "remote",
                "completion": "review",
                "auto_fix": false,
                orbit_types::workflow::REVIEW_ADMISSION_KEY: admission.review,
                orbit_types::workflow::SOURCE_REPAIR_KEY: admission,
            })),
            steps: Vec::new(),
            ..handback.clone()
        };
        save_run(&f, &old_run);
        let state = orbit_types::workflow::PipelineState::new(
            old_run_id.clone(),
            orbit_types::workflow::TASK_PR_PIPELINE_JOB.into(),
            old_run.input.clone().unwrap(),
        );
        write_run_state(f.runtime.stored(), &old_run_id, &state).unwrap();
        record_failed_pre_worktree_step(&f, &old_run_id);

        let link = SourceRepairLink {
            request_key: "stale-pre-readmit".into(),
            run_id: old_run_id.clone(),
        };
        host(&f)
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    append_history: vec![
                        TaskHistoryEntry::new(created_at, "system", SOURCE_REPAIR_RESERVED)
                            .with_note(Some(serde_json::to_string(&admission).unwrap()))
                            .with_decision(Some(TaskDecision::SourceRepairReserved(Box::new(
                                admission,
                            )))),
                        TaskHistoryEntry::new(created_at, "system", SOURCE_REPAIR_LINKED)
                            .with_note(Some(serde_json::to_string(&link).unwrap()))
                            .with_decision(Some(TaskDecision::SourceRepairLinked(link))),
                    ],
                    ..Default::default()
                },
            )
            .unwrap();
        host(&f)
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::InProgress),
                    expected_status: Some(TaskStatus::Review),
                    status_event: Some(SOURCE_REPAIR_READMITTED.into()),
                    status_note: Some("new readmission without a subsequent link".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        let pre_check_history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        let readmit_idx = pre_check_history
            .iter()
            .enumerate()
            .rev()
            .find(|(_, entry)| entry.to_status.is_some())
            .map(|(idx, entry)| {
                assert_eq!(entry.event, SOURCE_REPAIR_READMITTED);
                idx
            })
            .unwrap();
        assert!(
            pre_check_history[readmit_idx + 1..]
                .iter()
                .all(|entry| entry.event != SOURCE_REPAIR_LINKED),
            "precondition: no SOURCE_REPAIR_LINKED entry may follow the latest readmission"
        );

        finalize_job_run_with_reservation_cleanup(
            &f.runtime,
            &old_run_id,
            JobRunState::Failed,
            Utc::now(),
            Some(1),
            TaskReservationReleaseReason::RunTerminal,
        )
        .unwrap();
        assert_eq!(
            get_task(&f, &f.task).status,
            TaskStatus::InProgress,
            "a pre-readmission SOURCE_REPAIR_LINKED entry must not couple"
        );
    }

    // Subcase B: unrelated task.job_run_id outside the admitted lineage.
    {
        let (f, handback) = super::held_publication::owner_held_with_handback_held();
        let repair_run_id =
            admit_held_handback_repair(&f, &handback.run_id, "handback-unrelated-owner");
        f.start_actions(&repair_run_id);
        host(&f)
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    job_run_id: Some("jrun-unrelated-owner".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        record_failed_pre_worktree_step(&f, &repair_run_id);
        finalize_job_run_with_reservation_cleanup(
            &f.runtime,
            &repair_run_id,
            JobRunState::Failed,
            Utc::now(),
            Some(1),
            TaskReservationReleaseReason::RunTerminal,
        )
        .unwrap();
        assert_eq!(
            get_task(&f, &f.task).status,
            TaskStatus::InProgress,
            "a task bound to an unrelated job_run_id must not couple"
        );
    }

    // Subcase C: mismatched retry_source_run_id vs reservation binding.source_run_id.
    {
        let (f, handback) = super::held_publication::owner_held_with_handback_held();
        let repair_run_id =
            admit_held_handback_repair(&f, &handback.run_id, "handback-wrong-retry-src");
        f.start_actions(&repair_run_id);
        let mut repair_run = show_job_run_observed(f.runtime.stored(), &repair_run_id).unwrap();
        repair_run.retry_source_run_id = Some(f.source.run_id.clone());
        save_run(&f, &repair_run);
        record_failed_pre_worktree_step(&f, &repair_run_id);
        finalize_job_run_with_reservation_cleanup(
            &f.runtime,
            &repair_run_id,
            JobRunState::Failed,
            Utc::now(),
            Some(1),
            TaskReservationReleaseReason::RunTerminal,
        )
        .unwrap();
        assert_eq!(
            get_task(&f, &f.task).status,
            TaskStatus::InProgress,
            "a run whose retry_source_run_id disagrees with binding.source_run_id must not couple"
        );
    }
}

crate::scenario_table!(
    pre_worktree_recovery_scenarios,
    stale_pilot_preflight_refuses_before_reservation_and_review_repilot_recovers,
    pre_worktree_failure_auto_restores_review_and_completion_hold_instead_of_stranding,
    interrupted_pre_worktree_run_returns_to_review_with_its_hold_and_budget,
    pre_worktree_stop_keeps_the_prior_hold_when_the_reserved_head_matches_no_rule,
    recover_914_and_stranded_states_with_budget_and_post_worktree_guards,
    held_retry_pre_worktree_stop_restores_review_and_hold_when_owner_differs_from_source,
    held_retry_non_review_pre_worktree_stop_blocks_instead_of_stranding,
    superseded_successor_pre_worktree_stop_restores_review_and_hold,
    pre_readmission_link_and_unrelated_owner_do_not_couple_repair_run,
);
