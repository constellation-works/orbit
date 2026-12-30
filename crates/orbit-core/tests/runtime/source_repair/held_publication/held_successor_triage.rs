//! Answering a `block_triage` decision raised by the final recovery of a held
//! out-of-run auto-fix successor (the ORB-33362 shape), and ownership agreement
//! between `require_current_requeue_source` and the held-publication check.

use orbit_core::app::resident;
use orbit_core::app::task;
use orbit_core::app::task::{
    FinalRecoveryCompletion, FinalRecoveryRequest, TaskAddParams, TaskUpdateParams,
};
use orbit_engine::RunLifecycle;
use orbit_store::contract::JobRunStepParams;
use orbit_types::task::{
    CANDIDATE_DISCARDED_EVENT, DecisionRequest, DecisionRequestState, FINAL_RECOVERY_DECIDED_EVENT,
    TaskArtifact, TaskStatus,
};
use orbit_types::tool::McpCapability;
use orbit_types::workflow::{
    DeliveryRefusal, FailureHandoffDecision, JobRun, JobRunState, JobTargetType,
    REVIEW_DECISION_PENDING_ERROR_CODE, REVIEW_LANDING_DECISION_PENDING,
};
use std::path::Path;

use super::*;
use crate::task_delivery::source_repair::assert_card_is_plain;
use crate::task_delivery::source_repair::decision_answer::{answer, recorded_by_anyone};
use crate::task_delivery::source_repair::escalated_publication::green_forge;
use crate::task_delivery::source_repair::published_owner;

const FIXTURE_FIX_CONTENT: &str = "missing actor initializer fixed\n";

struct HeldSuccessorFixture {
    f: Fixture,
    successor: JobRun,
    published_head: String,
    local_repair_head: String,
    request: DecisionRequest,
}

/// Build the ORB-33362 shape:
/// - Bound run `B` (`f.source`) published PR #17 at head `P` (`f.head`) and
///   keeps `task.job_run_id = Some(B)`.
/// - Out-of-run auto-fix successor `S` (`retry_source_run_id = Some(B)`)
///   reused `B`'s published checkpoints, committed an unpublished local repair
///   `R` on `f.branch` (leaving `origin/<branch>` and PR #17 at `P`), recorded
///   `complete_pr` with `re_review_required: true` and `rebased.head_sha = R`
///   without running `re_push`, failed `re_review_gate_settle` with
///   `pr_failure_handoff` keeping the pipeline publication, escalated via
///   final recovery `decide` (blocking the task and raising `block_triage`),
///   and ended `Held` with `review_decision_pending`.
fn orb_33362_shape_fixture(decide_output: Value, red_checks: bool) -> HeldSuccessorFixture {
    let mut f = Fixture::new();
    task::update_task_as_human(
        &f.runtime,
        &f.task,
        TaskUpdateParams {
            context_files: Some(vec!["file:source.txt".into()]),
            ..Default::default()
        },
        "operator".into(),
    )
    .unwrap();
    // Match the ORB-33362 bound publisher shape: bound run B succeeded into review.
    f.source.state = JobRunState::Success;
    f.runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            tx.job_run()
                .put(&f.runtime.base().workspace_id().unwrap(), &f.source, None)
        })
        .unwrap();
    let global = f._root.path().join("global");
    let activities_dir = global.join("resources/activities");
    for name in ["pr_complete", "review_gate_settle", "pr_failure_handoff"] {
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("assets/activities/{name}.yaml")),
            activities_dir.join(format!("{name}.yaml")),
        )
        .unwrap();
    }
    let jobs_dir = global.join("resources/jobs");
    let base_yaml = std::fs::read_to_string(jobs_dir.join("task_pr_pipeline.yaml")).unwrap();
    let job_runs_dir = &f.runtime.base().paths().job_runs_dir;
    std::fs::create_dir_all(job_runs_dir).unwrap();
    std::fs::write(
        job_runs_dir.join(format!("{}.job.yaml", f.source.run_id)),
        &base_yaml,
    )
    .unwrap();

    // Extend the pipeline definition with the re-review steps for S
    // (`base_yaml` already has step 7 `complete_pr`).
    let extended_yaml = base_yaml.replace(
        "  task_delivery: {}",
        "  task_delivery: {}\n  failure_activity: pr_failure_handoff",
    ) + "    - {id: re_review_gate_settle, target: 'activity:review_gate_settle'}\n\
         \x20   - {id: re_push, target: 'activity:git_push'}\n";
    std::fs::write(jobs_dir.join("task_pr_pipeline.yaml"), &extended_yaml).unwrap();

    // Create the unpublished local repair commit R on top of P without pushing.
    let published_head = f.head.clone();
    std::fs::write(f.repo.join("fixture_fix.txt"), FIXTURE_FIX_CONTENT).unwrap();
    git(&f.repo, &["add", "fixture_fix.txt"]);
    git(
        &f.repo,
        &["commit", "-qm", "fix: add missing actor initializer"],
    );
    let local_repair_head = git(&f.repo, &["rev-parse", "HEAD"]);
    assert_ne!(local_repair_head, published_head);
    assert!(
        git(&f.repo, &["ls-remote", "origin", &f.branch]).starts_with(&published_head),
        "origin branch must remain at the published head P"
    );

    // Insert the out-of-run auto-fix successor S with retry_source_run_id = B.
    let mut successor = orbit_core::test_support::EngineHost::new(&f.runtime)
        .insert_job_run(
            "task_pr_pipeline",
            2,
            Utc::now() + chrono::Duration::seconds(1),
            Some(json!({
                "task_ids": [f.task],
                "completion": "done",
                "auto_fix": true,
                "out_of_run_auto_fix": {
                    "pr_number": "17",
                    "blocker": "failed_checks",
                    "head_sha": published_head,
                    "source_run_id": f.source.run_id,
                    "drain_run_id": "drain-1",
                }
            })),
            Some(f.source.run_id.clone()),
        )
        .unwrap();
    std::fs::write(
        job_runs_dir.join(format!("{}.job.yaml", successor.run_id)),
        &extended_yaml,
    )
    .unwrap();

    let mut s_state = f.state.clone();
    s_state.run_id = successor.run_id.clone();
    let complete_output = json!({
        "phase": "complete",
        "no_diff_expected": false,
        "re_review_required": true,
        "rebased": {
            "head": f.branch,
            "head_sha": local_repair_head,
            "head_sha_before": published_head,
            "remote_sha_before": published_head,
            "base": "main",
            "base_ref": "origin/main",
            "base_sha": f.base,
            "rewritten": false,
            "auto_fix": true,
        },
        "merge": {
            "merged": false,
            "reason": "auto_fix_repaired_reviewed_head",
            "pr_number": "17",
            "reviewed_head_sha": published_head,
        },
        "completed_task_ids": [],
        "skipped_task_ids": [],
    });
    // Step index 7 is `complete_pr` (after 0..=6 in Fixture's base YAML).
    s_state.record_pipeline_output("complete_pr", complete_output.clone());
    s_state.record_step(7, JobRunState::Success, Some(complete_output), None);

    let spec_digest = task::get_task(f.runtime.stored(), &f.task)
        .unwrap()
        .spec_digest();
    s_state.record_failure_activity(
        "pr_failure_handoff".into(),
        "re_review_gate_settle".into(),
        json!({
            "phase": "failure_handoff",
            "decision": FailureHandoffDecision::ReviewCompletionFailure.as_str(),
            "task_id": f.task,
            "handoff_run_id": successor.run_id,
            "task_spec_digest": spec_digest,
            "failed_step_id": "re_review_gate_settle",
            "pr_number": "17",
            "pr_url": "https://github.com/owner/repository/pull/17",
            "candidate_preserved": true,
            "task_status": "review",
        }),
    );
    orbit_core::app::run::write_run_state(f.runtime.stored(), &successor.run_id, &s_state).unwrap();

    // Final recovery on S escalates with verdict `decide` (while S is running,
    // before finalization parks S as Held with `review_decision_pending`).
    let task_before = task::get_task(f.runtime.stored(), &f.task).unwrap();
    let observed = task::final_recovery_revision(f.runtime.stored(), &task_before).unwrap();
    task::apply_final_recovery(
        &f.runtime,
        &FinalRecoveryRequest {
            task_id: f.task.clone(),
            run_id: successor.run_id.clone(),
            observed,
            repo_root: f.repo.clone(),
            base_ref: "origin/main".into(),
            completion: FinalRecoveryCompletion::Done,
            requeue_bound: Default::default(),
        },
        Some(&decide_output),
    )
    .unwrap();

    // Finalize S as `Held` with `review_decision_pending`.
    successor.state = JobRunState::Held;
    successor.pid = None;
    successor.pid_start_time = None;
    successor.finished_at = Some(Utc::now() + chrono::Duration::seconds(2));
    published_owner::save_run(&f, &successor);
    assert!(
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .complete_job_run_step(
                &successor.run_id,
                &JobRunStepParams {
                    step_index: 8,
                    target_type: JobTargetType::Activity,
                    target_id: "re_review_gate_settle".into(),
                    state: JobRunState::Held,
                    started_at: successor.created_at,
                    finished_at: successor.finished_at.unwrap(),
                    duration_ms: Some(1),
                    exit_code: Some(0),
                    lock_wait_ms: None,
                    agent_response_json: None,
                    error_code: Some(REVIEW_DECISION_PENDING_ERROR_CODE.into()),
                    error_message: Some(format!(
                        "re-review rejected candidate; {REVIEW_LANDING_DECISION_PENDING}"
                    )),
                },
            )
            .unwrap()
    );
    let successor =
        orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &successor.run_id).unwrap();

    let forge = green_forge(&mut f);
    if red_checks {
        forge.set(&published_head, &["Test"], &[], &["Check"]);
    }

    let task_after = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(task_after.status, TaskStatus::Blocked);
    assert_eq!(
        task_after.job_run_id.as_deref(),
        Some(f.source.run_id.as_str()),
        "task stays bound to publisher B while held auto-fix S is newest"
    );

    let request = task::get_task_decision_requests(&f.runtime, &f.task)
        .unwrap()
        .into_iter()
        .find(|req| req.state == DecisionRequestState::Open)
        .expect("final recovery opened a block_triage decision");

    HeldSuccessorFixture {
        f,
        successor,
        published_head,
        local_repair_head,
        request,
    }
}

fn resident_triage_broker(
    f: &Fixture,
) -> (String, orbit_core::runtime::plugin::broker::PluginBroker) {
    use crate::resident_cycle::{call, resident_test_broker};

    let workspace = f.runtime.base().workspace_id().unwrap();
    let mandate = task::add_task(
        &f.runtime,
        TaskAddParams {
            title: "[orchestration]: answer triage for held auto-fix successor".into(),
            tags: vec!["resident".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    task::update_task_as_human(
        &f.runtime,
        &mandate,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                json!({
                    "schema": "resident.mandate/v1",
                    "goal": "Answer reversible triage decisions",
                    "exit_criteria": ["The task is unblocked"],
                    "workspaces": [workspace],
                    "watch": {"tasks": [f.task]},
                    "crew": "fixture",
                    "cadence": {"heartbeat_minutes": 120}
                })
                .to_string(),
            )],
            ..Default::default()
        },
        "human:operator".into(),
    )
    .unwrap();
    call(
        &f.runtime,
        "orbit.resident.grant",
        json!({"task_id": mandate, "add": ["answer_triage"], "workspaces": [workspace]}),
        McpCapability::Operator,
    )
    .unwrap();
    let run = orbit_core::test_support::EngineHost::new(&f.runtime)
        .insert_job_run(
            "resident_cycle_pipeline",
            1,
            Utc::now(),
            Some(json!({"task_ids": [mandate]})),
            None,
        )
        .unwrap();
    resident::begin_resident_cycle(&f.runtime, &run.run_id, Utc::now()).unwrap();
    let broker = resident_test_broker(&f.runtime, &mandate, &run.run_id);
    (workspace, broker)
}

fn rewrite_decide_output() -> Value {
    json!({
        "decision": "decide",
        "summary": "Review blocked PR #17 on a layering finding. Choose how to supply the seat.",
        "options": [
            {
                "summary": "Resolve seat in composition before passing metadata to runtime",
                "consequence": "Keeps database access at the application boundary.",
                "rewrite": {
                    "acceptance_criteria": [
                        "Continue the same PR",
                        "Composition resolves seat metadata before entering runtime"
                    ]
                },
                "action": {"kind": "requeue"}
            },
            {
                "summary": "Pass a read-only seat resolver callback into runtime",
                "consequence": "Preserves lookup at record time while keeping DB in composition.",
                "rewrite": {
                    "acceptance_criteria": [
                        "Continue the same PR",
                        "Composition supplies a read-only seat resolver"
                    ]
                },
                "action": {"kind": "requeue"}
            }
        ],
        "recommended": 1
    })
}

/// Criterion 1 & 3 (exact ORB-33362 incident): a `decide` rewrite decision
/// raised by a held `review_decision_pending` auto-fix successor applies cleanly
/// both under a resident's `answer_triage` grant and by a human, without the
/// ambiguity refusal.
fn held_auto_fix_successor_decide_rewrite_applies_without_ambiguity() {
    use orbit_core::runtime::plugin::broker::{ForwardCallError, forward_call_with_status};
    use orbit_engine::PluginBrokerHandle;

    // 1. Resident answers the recommended option 1 under its `answer_triage` grant.
    {
        let fx = orb_33362_shape_fixture(rewrite_decide_output(), true);
        let opt1 = fx
            .request
            .answers
            .iter()
            .find(|a| a.id == "1")
            .expect("option 1 present");
        assert!(
            opt1.label.contains("candidate is discarded"),
            "rewrite option discloses candidate discard: {}",
            opt1.label
        );
        let (workspace, broker) = resident_triage_broker(&fx.f);
        let answered = forward_call_with_status(
            broker.socket_path(),
            "orbit.decision.answer",
            json!({
                "id": fx.request.id,
                "answer": "1",
                "note": "Composition should resolve seat metadata",
                "workspace": workspace,
                "model": "codex"
            }),
            &std::env::current_dir().unwrap(),
            Some(&workspace),
            "mcp",
        )
        .unwrap_or_else(|error| {
            let error = match error {
                ForwardCallError::CallerAudit(error) | ForwardCallError::BrokerAudit(error) => {
                    error
                }
            };
            panic!("resident triage answer must succeed: {error}")
        });
        assert_eq!(answered["state"], "answered");
        let task = task::get_task(fx.f.runtime.stored(), &fx.f.task).unwrap();
        assert_eq!(task.status, TaskStatus::Backlog);
        assert_eq!(
            task.acceptance_criteria,
            [
                "Continue the same PR",
                "Composition resolves seat metadata before entering runtime"
            ]
        );
        assert_eq!(recorded_by_anyone(&fx.f, CANDIDATE_DISCARDED_EVENT), 1);
    }

    // 2. Human operator answers option 1 directly.
    {
        let fx = orb_33362_shape_fixture(rewrite_decide_output(), true);
        answer(&fx.f, &fx.request, "1")
            .unwrap_or_else(|error| panic!("human triage answer must succeed: {error}"));
        let task = task::get_task(fx.f.runtime.stored(), &fx.f.task).unwrap();
        assert_eq!(task.status, TaskStatus::Backlog);
        assert_eq!(
            task::get_decision_request(&fx.f.runtime, &fx.request.id)
                .unwrap()
                .unwrap()
                .state,
            DecisionRequestState::Answered
        );
    }
}

/// Criterion 1 & 3: a non-rewrite `decide` `requeue` option on a held auto-fix
/// successor carries forward the successor's unpublished local repair commit
/// when PR checks are green, and when PR checks are red it refuses cleanly
/// naming the successor run, its unpublished local repair head, and `source_repair`.
fn held_auto_fix_successor_requeue_carries_local_repair_or_names_it_on_red_checks() {
    let requeue_decide = || {
        json!({
            "decision": "decide",
            "summary": "Re-review rejected the auto-fix candidate; choose whether to requeue.",
            "options": [
                {
                    "summary": "Requeue onto the auto-fix repair",
                    "consequence": "Carries the unpublished local repair into the next delivery.",
                    "action": {"kind": "requeue"}
                },
                {
                    "summary": "Archive the task",
                    "consequence": "Stops delivery.",
                    "action": {"kind": "archive"}
                }
            ],
            "recommended": 1
        })
    };

    // Part A: green checks on P -> recommended option 1 applies and carries R forward.
    {
        let fx = orb_33362_shape_fixture(requeue_decide(), false);
        answer(&fx.f, &fx.request, "1")
            .unwrap_or_else(|error| panic!("green requeue decision must apply: {error}"));

        let task = task::get_task(fx.f.runtime.stored(), &fx.f.task).unwrap();
        assert_eq!(task.status, TaskStatus::Backlog);
        assert_eq!(recorded_by_anyone(&fx.f, CANDIDATE_DISCARDED_EVENT), 0);
        let history = task::get_task_history(fx.f.runtime.stored(), &fx.f.task).unwrap();
        assert!(
            history.iter().any(|entry| {
                entry.event == FINAL_RECOVERY_DECIDED_EVENT
                    && entry
                        .note
                        .as_deref()
                        .is_some_and(|note| note.contains(&fx.successor.run_id))
            }),
            "final recovery requeue must be recorded against the held successor"
        );

        let holder =
            published_owner::add_holder_task(&fx.f, "Overlapping work", TaskStatus::Review);
        published_owner::set_status(&fx.f, &fx.f.task, TaskStatus::InProgress);
        let (next_run, setup) = published_owner::next_deferred(&fx.f);
        let next_checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
        let resumed = fx.f.action(
            "candidate_resume",
            json!({
                "job_run_id": next_run.run_id,
                "task_ids": [fx.f.task],
                "workspace_path": next_checkout,
                "base_sha": setup["base_sha"],
                "prior_job_run_id": fx.f.source.run_id,
            }),
        );
        assert_eq!(resumed["outcome"], "resumed_carried", "{resumed}");
        assert_eq!(resumed["source_run_id"], fx.successor.run_id);
        assert_eq!(resumed["reused_head_sha"], fx.published_head);
        assert_eq!(resumed["source_sha"], fx.local_repair_head);
        assert_eq!(
            std::fs::read_to_string(next_checkout.join("fixture_fix.txt")).unwrap(),
            FIXTURE_FIX_CONTENT,
            "next delivery carries forward the successor's unpublished local repair"
        );
        published_owner::checkpoint(&fx.f, &next_run.run_id, 6, "resume_candidate", resumed);
        published_owner::finalize_footprint_hold(
            &fx.f,
            &next_run.run_id,
            "agent_implement",
            &holder,
            7,
            "implement_one",
        );
        published_owner::set_status(&fx.f, &holder, TaskStatus::Done);
        let (second, setup) = published_owner::next(&fx.f);
        assert_eq!(setup["prior_job_run_id"], next_run.run_id);
        let carried = fx.f.action(
            "candidate_resume",
            json!({
                "job_run_id":second.run_id, "task_ids":[fx.f.task],
                "workspace_path":setup["workspace_path"],
                "base_sha":setup["base_sha"], "prior_job_run_id":next_run.run_id,
            }),
        );
        assert_eq!(carried["source_run_id"], fx.successor.run_id);
        assert_eq!(carried["source_sha"], fx.local_repair_head);
    }

    // Part B: red checks on P -> requeue refusal names S, local repair R, and source_repair.
    {
        let fx = orb_33362_shape_fixture(requeue_decide(), true);
        let error = answer(&fx.f, &fx.request, "1").unwrap_err().to_string();
        assert!(
            error.contains("required checks failed")
                && error.contains(&fx.successor.run_id)
                && error.contains(&fx.local_repair_head)
                && error.contains("source_repair"),
            "red-check requeue refusal must name successor, local repair and source_repair: {error}"
        );
        assert!(
            !error.contains("newer execution makes publication association ambiguous"),
            "must not fail with generic ambiguity refusal: {error}"
        );
        assert_eq!(
            task::get_task(fx.f.runtime.stored(), &fx.f.task)
                .unwrap()
                .status,
            TaskStatus::Blocked
        );
        assert_eq!(
            task::get_decision_request(&fx.f.runtime, &fx.request.id)
                .unwrap()
                .unwrap()
                .state,
            DecisionRequestState::Open
        );
    }
}

/// Criterion 2 & 3: `require_current_requeue_source` and the held-publication
/// check agree that the held review-decision successor `S` holds source repair;
/// bound run `B` refuses naming `S`, its unpublished local repair, and the
/// command, while `source_repair` on `S` succeeds and carries forward the
/// unpublished local repair commit. Tampered checkpoints stay refused.
fn require_current_requeue_source_and_held_publication_agree_on_held_successor() {
    let fx = orb_33362_shape_fixture(rewrite_decide_output(), true);

    // 1. Targeting bound run B refuses naming held successor S, local repair R, and source_repair.
    let bound_err = orbit_core::adapter::tool_execution::run_tool_as_human(
        &fx.f.runtime,
        "orbit.workflow.run.resume",
        handback_request(&fx.f, &fx.f.source.run_id, "inspect"),
    )
    .unwrap_err()
    .to_string();
    assert!(
        bound_err.contains(&fx.successor.run_id)
            && bound_err.contains(&fx.local_repair_head)
            && bound_err.contains("source_repair"),
        "bound run refusal must direct to held successor and name local repair: {bound_err}"
    );

    // 2. Adversarial tamper checks on S's checkpoints stay fail-closed.
    let original_state =
        orbit_core::app::run::read_run_state(fx.f.runtime.stored(), &fx.successor.run_id)
            .unwrap()
            .unwrap();
    {
        // Tampered `complete_pr.rebased.head_sha_before`
        let mut bad = original_state.clone();
        bad.pipeline["complete_pr"]["rebased"]["head_sha_before"] = json!(fx.f.base);
        bad.step_outputs
            .insert(7, bad.pipeline["complete_pr"].clone());
        orbit_core::app::run::write_run_state(fx.f.runtime.stored(), &fx.successor.run_id, &bad)
            .unwrap();
        let err = orbit_core::adapter::tool_execution::run_tool_as_human(
            &fx.f.runtime,
            "orbit.workflow.run.resume",
            handback_request(&fx.f, &fx.successor.run_id, "inspect"),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("source repair refused"), "{err}");

        // Tampered `handoff_run_id` in failure_activity_checkpoint
        let mut bad_handoff = original_state.clone();
        bad_handoff
            .failure_activity_checkpoint
            .as_mut()
            .unwrap()
            .output["handoff_run_id"] = json!("jrun-foreign");
        orbit_core::app::run::write_run_state(
            fx.f.runtime.stored(),
            &fx.successor.run_id,
            &bad_handoff,
        )
        .unwrap();
        let err = orbit_core::adapter::tool_execution::run_tool_as_human(
            &fx.f.runtime,
            "orbit.workflow.run.resume",
            handback_request(&fx.f, &fx.successor.run_id, "inspect"),
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("held publication is no longer the task's bound run"),
            "{err}"
        );

        // Recorded `re_push` invalidates unpublished completion tip
        let mut bad_pushed = original_state.clone();
        bad_pushed.record_pipeline_output("re_push", json!({"phase": "push"}));
        orbit_core::app::run::write_run_state(
            fx.f.runtime.stored(),
            &fx.successor.run_id,
            &bad_pushed,
        )
        .unwrap();
        let err = orbit_core::adapter::tool_execution::run_tool_as_human(
            &fx.f.runtime,
            "orbit.workflow.run.resume",
            handback_request(&fx.f, &fx.successor.run_id, "inspect"),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("retained local branch moved"), "{err}");

        orbit_core::app::run::write_run_state(
            fx.f.runtime.stored(),
            &fx.successor.run_id,
            &original_state,
        )
        .unwrap();
    }

    // 3. Targeting held successor S succeeds, binds candidate_head_sha = R, and carries R forward.
    let inspected = orbit_core::adapter::tool_execution::run_tool_as_human(
        &fx.f.runtime,
        "orbit.workflow.run.resume",
        handback_request(&fx.f, &fx.successor.run_id, "inspect"),
    )
    .unwrap_or_else(|error| panic!("inspect on held successor S must succeed: {error}"));
    assert_eq!(inspected["binding"]["source_run_id"], fx.successor.run_id);
    assert_eq!(inspected["binding"]["head_sha"], fx.published_head);
    assert_eq!(
        inspected["binding"]["candidate_head_sha"],
        fx.local_repair_head
    );

    let mut submit = handback_request(&fx.f, &fx.successor.run_id, "submit");
    submit["source_repair"]["binding"] = inspected["binding"].clone();
    submit["source_repair"]["request_key"] = json!("held-successor-repair-1");
    submit["source_repair"]["diagnosis"] =
        json!("Carry the fixture fix forward and resolve the layering finding.");
    let admitted = orbit_core::adapter::tool_execution::run_tool_as_human(
        &fx.f.runtime,
        "orbit.workflow.run.resume",
        submit,
    )
    .unwrap_or_else(|error| panic!("submit on held successor S must succeed: {error}"));
    let repair_id = admitted["run_id"].as_str().unwrap();
    assert_eq!(admitted["retry_source_run_id"], fx.successor.run_id);
    assert_eq!(
        task::get_decision_request(&fx.f.runtime, &fx.request.id)
            .unwrap()
            .unwrap()
            .state,
        DecisionRequestState::Superseded,
        "submitting source_repair supersedes the open block_triage decision"
    );

    fx.f.wait(repair_id);
    fx.f.start_actions(repair_id);
    let setup = fx.f.action(
        "worktree_setup",
        json!({
            "job_run_id": repair_id,
            "task_ids": [fx.f.task],
            "base": "main",
            "base_sync": "remote",
        }),
    );
    let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
    let resumed = fx.f.action(
        "candidate_resume",
        json!({
            "job_run_id": repair_id,
            "task_ids": [fx.f.task],
            "workspace_path": checkout,
            "base_sha": setup["base_sha"],
            "prior_job_run_id": fx.f.source.run_id,
        }),
    );
    assert_eq!(resumed["outcome"], "resumed_repaired", "{resumed}");
    assert_eq!(resumed["reused_head_sha"], fx.published_head);
    assert_eq!(resumed["source_sha"], fx.local_repair_head);
    assert_eq!(
        std::fs::read_to_string(checkout.join("fixture_fix.txt")).unwrap(),
        FIXTURE_FIX_CONTENT,
        "explicit source_repair carries forward the held successor's local repair"
    );
}

/// Criterion 4: when a held successor truly cannot apply a non-rewrite backlog
/// return (such as `delivery_repair_dispatched` or
/// `delivery_check_evidence_inconclusive`), final recovery does not raise
/// options that would be refused; it strips them (falling back to `dismiss`
/// when none remain) and names the run to act on and the operator command.
fn unapplicable_held_successor_strips_refused_options_and_names_command() {
    // Case A: RepairDispatched held hand-back with only non-rewrite backlog-return options.
    {
        let (f, handback) = owner_held_with_handback_held();
        let current = task::get_task(f.runtime.stored(), &f.task).unwrap();
        let observed = task::final_recovery_revision(f.runtime.stored(), &current).unwrap();
        task::apply_final_recovery(
            &f.runtime,
            &FinalRecoveryRequest {
                task_id: f.task.clone(),
                run_id: handback.run_id.clone(),
                observed,
                repo_root: f.repo.clone(),
                base_ref: "origin/main".into(),
                completion: FinalRecoveryCompletion::Done,
                requeue_bound: Default::default(),
            },
            Some(&json!({
                "decision": "decide",
                "summary": "Auto-fix held after repair dispatch; choose next step.",
                "options": [
                    {
                        "summary": "Requeue task",
                        "consequence": "Returns to backlog.",
                        "action": {"kind": "requeue"}
                    },
                    {
                        "summary": "Switch crew",
                        "consequence": "Tries another crew.",
                        "action": {"kind": "change_crew", "crew": "haiku"}
                    }
                ],
                "recommended": 1
            })),
        )
        .unwrap();
        let request = task::get_task_decision_requests(&f.runtime, &f.task)
            .unwrap()
            .into_iter()
            .find(|req| req.state == DecisionRequestState::Open)
            .expect("decision raised");
        assert_eq!(
            request
                .answers
                .iter()
                .map(|a| a.id.as_str())
                .collect::<Vec<_>>(),
            ["dismiss"],
            "unapplicable backlog-return options must be stripped to dismiss: {:?}",
            request.answers
        );
        assert_eq!(request.recommended.as_deref(), Some("dismiss"));
        assert_card_is_plain(&request);
        let action = request.operator_detail.as_deref().unwrap_or("");
        assert!(
            action.contains(&handback.run_id) && action.contains("source_repair"),
            "the detail must name the held run and source_repair command: {action}"
        );
        answer(&f, &request, "dismiss").unwrap();
        assert_eq!(
            task::get_task(f.runtime.stored(), &f.task).unwrap().status,
            TaskStatus::Blocked
        );
    }

    // Case B: CheckEvidenceInconclusive held successor with one unapplicable
    // requeue and one applicable reject -> keeps reject and names `orbit job resume <run>`.
    {
        let f = held_completion_fixture_with(DeliveryRefusal::CompletionBudgetExpired);
        let held = insert_held_retry(
            &f,
            json!({"task_ids": [f.task], "completion": "done", "auto_fix": true}),
            DeliveryRefusal::CheckEvidenceInconclusive,
        );
        let current = task::get_task(f.runtime.stored(), &f.task).unwrap();
        let observed = task::final_recovery_revision(f.runtime.stored(), &current).unwrap();
        task::apply_final_recovery(
            &f.runtime,
            &FinalRecoveryRequest {
                task_id: f.task.clone(),
                run_id: held.run_id.clone(),
                observed,
                repo_root: f.repo.clone(),
                base_ref: "origin/main".into(),
                completion: FinalRecoveryCompletion::Done,
                requeue_bound: Default::default(),
            },
            Some(&json!({
                "decision": "decide",
                "summary": "Checks were inconclusive; choose next step.",
                "options": [
                    {
                        "summary": "Requeue task",
                        "consequence": "Returns to backlog.",
                        "action": {"kind": "requeue"}
                    },
                    {
                        "summary": "Reject task",
                        "consequence": "Closes the task.",
                        "action": {"kind": "reject"}
                    }
                ],
                "recommended": 1
            })),
        )
        .unwrap();
        let request = task::get_task_decision_requests(&f.runtime, &f.task)
            .unwrap()
            .into_iter()
            .find(|req| req.state == DecisionRequestState::Open)
            .expect("decision raised");
        assert_eq!(
            request
                .answers
                .iter()
                .map(|a| a.id.as_str())
                .collect::<Vec<_>>(),
            ["2"],
            "only the applicable option remains: {:?}",
            request.answers
        );
        assert_eq!(request.recommended, None);
        assert_card_is_plain(&request);
        let action = request.operator_detail.as_deref().unwrap_or("");
        assert!(
            action.contains(&format!("orbit job resume {}", held.run_id)),
            "the detail must name the held run and resume command: {action}"
        );
    }
}

crate::scenario_table!(
    held_successor_triage_source_repair,
    held_auto_fix_successor_decide_rewrite_applies_without_ambiguity,
    held_auto_fix_successor_requeue_carries_local_repair_or_names_it_on_red_checks,
    require_current_requeue_source_and_held_publication_agree_on_held_successor,
    unapplicable_held_successor_strips_refused_options_and_names_command,
);
