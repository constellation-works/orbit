//! Review interruption and external evidence through runtime/tool boundaries.

use chrono::Utc;
use orbit_core::app::task;
use orbit_core::runtime::audit::run::AuditStepOutcome;
use orbit_engine::{Dispatch, ReviewGate, RunLifecycle};
use orbit_engine::{
    DispatchError, ReviewReleaseRequest, ReviewerInvocationRequest, TaskAutomationUpdate,
    execute_deterministic_action,
};
use orbit_types::task::TaskStatus;
use orbit_types::workflow::{
    JobRunState, REVIEW_EVIDENCE_HOLD_ARTIFACT, REVIEW_GATE_ARTIFACT, REVIEW_MANIFEST_ARTIFACT,
    REVIEW_REPORT_ARTIFACT, ReviewAttemptState, ReviewCertificate, ReviewEvidenceHold,
    ReviewGateRefusal, ReviewManifest, ReviewVerdict, ReviewerInvocationEvent, ValidationOutcome,
};
use serde_json::{Value, json};

use super::review_gate_audit::Fixture;

pub(super) fn attach(fixture: &Fixture, path: &str, content: &Value) {
    let source = fixture.repo.join(".orbit/tmp").join(path);
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(&source, content.to_string()).unwrap();
    orbit_core::adapter::tool_execution::run_tool(
        &fixture.runtime,
        "orbit.task.artifact.put",
        json!({
            "id": fixture.task_id, "model": "codex", "path": path, "source_path": source,
        }),
    )
    .unwrap();
}

/// Attach `content` as an operator does from the bare CLI: a human actor with
/// no agent identity, a writer review evidence accepts [ORB-14530]. `attach`
/// is an agent's put, which never counts as evidence.
pub(super) fn attach_as_operator(fixture: &Fixture, path: &str, content: &Value) {
    task::update_task_with_identity(
        &orbit_core::runtime::with_actor(
            fixture.runtime.clone(),
            orbit_core::runtime::context::ActorIdentity::human("human:operator"),
        ),
        &fixture.task_id,
        orbit_core::app::task::TaskUpdateParams {
            upsert_artifacts: vec![orbit_types::task::TaskArtifact {
                path: path.into(),
                media_type: "application/json".into(),
                content: content.to_string().into_bytes(),
                created_by: None,
            }],
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
}

pub(super) fn interrupted_report(fixture: &Fixture) -> Value {
    json!({
        "schema_version": 1, "attempt_id": fixture.input["admission"]["attempt_id"],
        "verdict": "incomplete", "summary": "Inspected error paths; platform checks remain.",
        "findings": [],
        "validation": [{"id": "V1", "command": "fixture check", "outcome": "passed", "role": "required"}],
        "escalation": "External checks pending",
    })
}

fn fresh_review(fixture: &mut Fixture, hold: &ReviewEvidenceHold) -> String {
    let previous = orbit_core::app::run::show_job_run(&fixture.runtime, &hold.run_id).unwrap();
    let next = orbit_core::test_support::EngineHost::new(&fixture.runtime)
        .insert_job_run("task_pr_pipeline", 1, Utc::now(), previous.input, None)
        .unwrap();
    orbit_core::test_support::EngineHost::new(&fixture.runtime)
        .apply_task_automation_update(
            &fixture.task_id,
            orbit_engine::TaskAutomationUpdate {
                status: Some(TaskStatus::InProgress),
                job_run_id: Some(next.run_id.clone()),
                ..Default::default()
            },
        )
        .unwrap();
    fixture.input["job_run_id"] = json!(next.run_id);
    fixture.admit();
    assert_ne!(fixture.input["admission"]["attempt_id"], hold.attempt_id);
    next.run_id
}

pub(super) fn manifest(fixture: &Fixture) -> ReviewManifest {
    serde_json::from_slice(
        &task::get_task_artifact(
            fixture.runtime.stored(),
            &fixture.task_id,
            REVIEW_MANIFEST_ARTIFACT,
        )
        .unwrap()
        .unwrap()
        .content,
    )
    .unwrap()
}

/// Run admission and settlement in the persisted worker, with every recovery
/// hook configured. Reports still arrive through the reviewer's artifact tool.
pub(super) fn run_review_pipeline(fixture: &Fixture) {
    // Shipped job names resolve from the fixture's global catalog.
    let resources = fixture.runtime.paths().global_dir.join("resources");
    std::fs::create_dir_all(resources.join("jobs")).unwrap();
    std::fs::create_dir_all(resources.join("activities")).unwrap();
    std::fs::write(resources.join("activities/unexpected_recovery.yaml"), json!({
        "schemaVersion": 2, "kind": "Activity", "metadata": {"name": "unexpected_recovery"},
        "spec": {"type": "deterministic", "description": "Record any unexpected recovery or publication",
            "input_schema_json": {}, "output_schema_json": {},
            "action": "orbit_tool_call", "config": {
            "tool_name": "orbit.task.update",
            "args": {"id": fixture.task_id, "model": "codex", "comment": "Unexpected recovery ran"},
        }},
    }).to_string()).unwrap();
    let mut settle_input = fixture.input.clone();
    settle_input["admission"] = json!("{{ steps.review_gate_admit.output }}");
    std::fs::write(
        resources.join("jobs/task_pr_pipeline.yaml"),
        json!({
            "schemaVersion": 2, "kind": "Job", "metadata": {"name": "task_pr_pipeline"},
            "spec": {
                "state": "enabled", "kind": "workflow",
                "failure_activity": "unexpected_recovery",
                "final_recovery_activity": "unexpected_recovery",
                "steps": [{
                    "id": "review_gate_admit", "default_input": fixture.input,
                    "spec": {"type": "deterministic", "action": "review_gate_admit", "config": {}},
                }, {
                    "id": "review_gate_settle", "default_input": settle_input,
                    "retry": {"max_attempts": 3, "initial_backoff_ms": 1, "backoff_cap_ms": 1},
                    "recovery_activity": "unexpected_recovery",
                    "spec": {"type": "deterministic", "action": "review_gate_settle", "config": {}},
                }, {
                    "id": "publish", "target": "activity:unexpected_recovery",
                }],
            },
        })
        .to_string(),
    )
    .unwrap();
    orbit_core::app::run::execute_pipeline_run_worker(
        &fixture.runtime,
        fixture.input["job_run_id"].as_str().unwrap(),
    )
    .unwrap();
}

/// [ORB-15094] The manifest advertises the deadline the reviewer process is
/// given, for a `review.minutes` below, at and above the activity's 3600 s wall
/// clock. The deadline is all the seconds the review has left.
fn the_manifest_advertises_the_deadline_the_host_hands_the_reviewer() {
    for (minutes, deadline_seconds) in [(30_u32, 1800_u64), (60, 3600), (120, 7200)] {
        let mut fixture = Fixture::new_with_review_minutes(minutes);
        fixture.admit();
        RunLifecycle::mark_job_run_running(
            &orbit_core::test_support::EngineHost::new(&fixture.runtime),
            fixture.input["job_run_id"].as_str().unwrap(),
            Utc::now(),
            std::process::id(),
        )
        .unwrap();
        let advertised = manifest(&fixture);
        assert_eq!(advertised.budget.minutes, minutes);
        let bound = ReviewGate::record_reviewer_invocation(
            &orbit_core::test_support::EngineHost::new(&fixture.runtime),
            &ReviewerInvocationRequest {
                run_id: fixture.input["job_run_id"].as_str().unwrap().into(),
                lineage_key: fixture.input["admission"]["lineage_key"]
                    .as_str()
                    .unwrap()
                    .into(),
                attempt_id: fixture.input["admission"]["attempt_id"]
                    .as_str()
                    .unwrap()
                    .into(),
                event: ReviewerInvocationEvent::Started,
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            bound, deadline_seconds,
            "review.minutes = {minutes}: the reviewer's bound is not capped by the activity's wall clock"
        );
        assert_eq!(
            advertised.remaining.seconds, bound,
            "review.minutes = {minutes}: the manifest must advertise the deadline the reviewer is given"
        );
        assert_eq!(
            fixture.input["admission"]["remaining"]["seconds"], bound,
            "review.minutes = {minutes}: admission reports the same deadline"
        );
    }
}

fn timeout_retains_partial_report_and_budget_and_resumes_the_same_review() {
    let mut fixture = Fixture::new();
    fixture.admit();
    RunLifecycle::mark_job_run_running(
        &orbit_core::test_support::EngineHost::new(&fixture.runtime),
        fixture.input["job_run_id"].as_str().unwrap(),
        Utc::now(),
        std::process::id(),
    )
    .unwrap();
    let partial = interrupted_report(&fixture);
    fixture.put_report(&partial);
    let request = |event| ReviewerInvocationRequest {
        run_id: fixture.input["job_run_id"].as_str().unwrap().into(),
        lineage_key: fixture.input["admission"]["lineage_key"]
            .as_str()
            .unwrap()
            .into(),
        attempt_id: fixture.input["admission"]["attempt_id"]
            .as_str()
            .unwrap()
            .into(),
        event,
    };
    let bound = ReviewGate::record_reviewer_invocation(
        &orbit_core::test_support::EngineHost::new(&fixture.runtime),
        &request(ReviewerInvocationEvent::Started),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        bound, 600,
        "the reviewer may use all of the captured budget"
    );
    // The reviewer is cut short before its deadline; a reviewer that ran to
    // the deadline would have spent the review's minutes.
    let ran = bound / 2;
    let finished = request(ReviewerInvocationEvent::TimedOut {
        runtime_seconds: ran,
    });
    ReviewGate::record_reviewer_invocation(
        &orbit_core::test_support::EngineHost::new(&fixture.runtime),
        &finished,
    )
    .unwrap();
    ReviewGate::release_review_attempt(
        &orbit_core::test_support::EngineHost::new(&fixture.runtime),
        &ReviewReleaseRequest {
            run_id: finished.run_id.clone(),
            lineage_key: finished.lineage_key.clone(),
            attempt_id: finished.attempt_id.clone(),
        },
    )
    .unwrap();
    let ledger = fixture
        .runtime
        .sqlite_store()
        .unwrap()
        .read()
        .and_then(|snapshot| {
            snapshot.review().ledger(
                &fixture.runtime.workspace_id().unwrap(),
                &finished.lineage_key,
            )
        })
        .unwrap()
        .unwrap();
    assert_eq!(
        ledger.attempts[0].state,
        ReviewAttemptState::Settled {
            verdict: ReviewVerdict::Incomplete
        }
    );
    assert_eq!(
        ledger.consumed_seconds, ran,
        "only runtime actually spent counts"
    );
    assert!(ledger.remaining_at(Utc::now()).seconds > 0);
    let kept = task::get_task_artifact(
        fixture.runtime.stored(),
        &fixture.task_id,
        REVIEW_REPORT_ARTIFACT,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&kept.content).unwrap(),
        partial
    );
    RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(&fixture.runtime),
        &fixture.task_id,
        TaskAutomationUpdate {
            status: Some(TaskStatus::Backlog),
            status_event: Some("review_timeout_incomplete".into()),
            status_note: Some(format!("run={}, reviewer timed out", finished.run_id)),
            ..Default::default()
        },
    )
    .unwrap();
    RunLifecycle::finalize_job_run(
        &orbit_core::test_support::EngineHost::new(&fixture.runtime),
        &finished.run_id,
        JobRunState::Failed,
        Utc::now(),
        None,
    )
    .unwrap();
    assert_eq!(
        task::get_task(fixture.runtime.stored(), &fixture.task_id)
            .unwrap()
            .status,
        TaskStatus::Backlog
    );
    fixture.admit();
    assert_eq!(fixture.input["admission"]["decision"], "resumed");
    assert_eq!(
        fixture.input["admission"]["attempt_id"],
        finished.attempt_id
    );
    let manifest = task::get_task_artifact(
        fixture.runtime.stored(),
        &fixture.task_id,
        "review-manifest.json",
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&manifest.content).unwrap()["previous_report"],
        partial
    );
    let mut completed = partial;
    completed["verdict"] = json!("accept");
    completed["escalation"] = Value::Null;
    fixture.put_report(&completed);
    assert_eq!(fixture.settle().unwrap()["gate"], "passed");
}

fn git(repo: &std::path::Path, args: &[&str]) -> String {
    let mut command = crate::git_test_support::command();
    let output = command.args(args).current_dir(repo).output().unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

/// Give the fixture repository a bare `origin` so the failure handoff can push.
fn add_origin(fixture: &Fixture) {
    let remote = fixture._root.path().join("remote.git");
    git(&fixture.repo, &["init", "--bare", remote.to_str().unwrap()]);
    git(
        &fixture.repo,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
}

/// Start a fresh delivery run for the task, as a requeue does.
fn start_fresh_run(fixture: &mut Fixture) {
    let previous = orbit_core::app::run::show_job_run(
        &fixture.runtime,
        fixture.input["job_run_id"].as_str().unwrap(),
    )
    .unwrap();
    let next = orbit_core::test_support::EngineHost::new(&fixture.runtime)
        .insert_job_run("task_pr_pipeline", 1, Utc::now(), previous.input, None)
        .unwrap();
    assert!(next.retry_source_run_id.is_none());
    assert_ne!(next.run_id, previous.run_id);
    orbit_core::test_support::EngineHost::new(&fixture.runtime)
        .apply_task_automation_update(
            &fixture.task_id,
            orbit_engine::TaskAutomationUpdate {
                status: Some(TaskStatus::InProgress),
                job_run_id: Some(next.run_id.clone()),
                ..Default::default()
            },
        )
        .unwrap();
    fixture.input["job_run_id"] = json!(next.run_id);
}

/// Admit the current run, time its reviewer out, and run the failure handoff.
/// Returns the handoff output; the caller finalizes the run.
fn reviewer_timeout_handoff(fixture: &mut Fixture) -> Value {
    fixture.admit();
    RunLifecycle::mark_job_run_running(
        &orbit_core::test_support::EngineHost::new(&fixture.runtime),
        fixture.input["job_run_id"].as_str().unwrap(),
        Utc::now(),
        std::process::id(),
    )
    .unwrap();
    fixture.put_report(&interrupted_report(fixture));
    let request = |event| ReviewerInvocationRequest {
        run_id: fixture.input["job_run_id"].as_str().unwrap().into(),
        lineage_key: fixture.input["admission"]["lineage_key"]
            .as_str()
            .unwrap()
            .into(),
        attempt_id: fixture.input["admission"]["attempt_id"]
            .as_str()
            .unwrap()
            .into(),
        event,
    };
    let bound = ReviewGate::record_reviewer_invocation(
        &orbit_core::test_support::EngineHost::new(&fixture.runtime),
        &request(ReviewerInvocationEvent::Started),
    )
    .unwrap()
    .unwrap();
    ReviewGate::record_reviewer_invocation(
        &orbit_core::test_support::EngineHost::new(&fixture.runtime),
        &request(ReviewerInvocationEvent::TimedOut {
            runtime_seconds: bound,
        }),
    )
    .unwrap();
    // The executor's own timeout refusal; `review_fixes` in orbit-engine
    // covers the executor raising it for a timed-out reviewer.
    let timed_out = DispatchError::ReviewGateRefused {
        action: "review".into(),
        refusal: ReviewGateRefusal::TimeoutIncomplete,
        message: "review_timeout_incomplete: reviewer exceeded its wall clock".into(),
    };
    review_gate_handoff(fixture, "review", &timed_out, &fixture.input["admission"])
}

/// Run the failure handoff the executor dispatches when `failed_step_id`
/// fails with `refused`: its input carries the error code the executor
/// derives from that error, as a run's terminal failure hook does.
fn review_gate_handoff(
    fixture: &Fixture,
    failed_step_id: &str,
    refused: &DispatchError,
    admission: &Value,
) -> Value {
    let owner_run_id = fixture.input["job_run_id"].as_str().unwrap();
    let host = orbit_core::test_support::EngineHost::new(&fixture.runtime);
    let run_id = match RunLifecycle::job_run_state(&host, owner_run_id).unwrap() {
        Some(state) if state.is_terminal() => {
            let source = RunLifecycle::get_job_run(&host, owner_run_id)
                .unwrap()
                .unwrap();
            let retry = RunLifecycle::insert_job_run(
                &host,
                &source.job_id,
                source.attempt + 1,
                Utc::now(),
                source.input,
                Some(source.run_id),
            )
            .unwrap();
            RunLifecycle::mark_job_run_running(
                &host,
                &retry.run_id,
                Utc::now(),
                std::process::id(),
            )
            .unwrap();
            retry.run_id
        }
        _ => owner_run_id.to_string(),
    };
    let mut pipeline = json!({
        "worktree": {"job_run_id": owner_run_id, "workspace_path": fixture.repo},
        "sync_base": {"base": "main", "base_ref": "main"},
    });
    if !admission.is_null() {
        pipeline["review_gate_admit"] = admission.clone();
    }
    execute_deterministic_action(
        &orbit_core::test_support::EngineHost::new(&fixture.runtime),
        "pr_failure_handoff",
        &json!({}),
        &json!({
        "failed_step_id": failed_step_id, "error_code": refused.failure_code(),
        "error_message": refused.to_string(),
        "run_id": run_id,
        "job_input": {"task_ids": [fixture.task_id], "base_branch": "main", "base_sync": "local"},
        "pipeline": pipeline,
    }), false, &Default::default(), None).unwrap()
}

fn finalize_failed_run(fixture: &Fixture) {
    RunLifecycle::finalize_job_run(
        &orbit_core::test_support::EngineHost::new(&fixture.runtime),
        fixture.input["job_run_id"].as_str().unwrap(),
        JobRunState::Failed,
        Utc::now(),
        None,
    )
    .unwrap();
}

/// The latest status decision recorded in task history.
fn latest_decision(fixture: &Fixture) -> orbit_types::task::TaskHistoryEntry {
    task::get_task_history(fixture.runtime.stored(), &fixture.task_id)
        .unwrap()
        .into_iter()
        .rev()
        .find(|entry| entry.to_status.is_some())
        .unwrap()
}

fn fresh_run_timeouts_are_bounded_by_task_and_tree_not_commit_or_lineage() {
    let mut fixture = Fixture::new();
    let repo = fixture.repo.clone();
    add_origin(&fixture);
    let initial_commit = git(&repo, &["rev-parse", "HEAD"]);
    let initial_tree = git(&repo, &["rev-parse", "HEAD^{tree}"]);
    let mut previous_lineage = Value::Null;
    let mut previous_commit = initial_commit.clone();

    // Re-committing the same tree, then changing and restoring it, must not
    // erase the earlier timeout's durable bound (F2026-10-131).
    for (index, expected_status) in [
        TaskStatus::Backlog,
        TaskStatus::Blocked,
        TaskStatus::Backlog,
        TaskStatus::Blocked,
    ]
    .into_iter()
    .enumerate()
    {
        if index > 0 {
            match index {
                1 => {
                    git(
                        &repo,
                        &["commit", "--allow-empty", "-m", "rewritten candidate"],
                    );
                }
                2 => {
                    std::fs::write(repo.join("candidate.txt"), "repaired\n").unwrap();
                    git(&repo, &["add", "candidate.txt"]);
                    git(&repo, &["commit", "-m", "changed candidate tree"]);
                }
                _ => {
                    git(
                        &repo,
                        &["restore", "--source", &initial_commit, "candidate.txt"],
                    );
                    git(&repo, &["add", "candidate.txt"]);
                    git(&repo, &["commit", "-m", "restore original candidate tree"]);
                }
            }
            start_fresh_run(&mut fixture);
        }
        let handoff = reviewer_timeout_handoff(&mut fixture);
        assert_ne!(
            fixture.input["admission"]["lineage_key"], previous_lineage,
            "each fresh run starts a new review lineage"
        );
        previous_lineage = fixture.input["admission"]["lineage_key"].clone();
        assert_eq!(handoff["pr_created"], false);
        if index != 2 {
            assert_eq!(handoff["candidate_tree"], initial_tree);
        } else {
            assert_ne!(handoff["candidate_tree"], initial_tree);
        }
        if index > 0 {
            assert_ne!(handoff["head_sha"], previous_commit);
        }
        previous_commit = handoff["head_sha"].as_str().unwrap().into();
        let decision = latest_decision(&fixture);
        assert_eq!(decision.to_status, Some(expected_status));
        assert_eq!(
            decision.event,
            if expected_status == TaskStatus::Blocked {
                "review_timeout_requeue_exhausted"
            } else {
                "review_timeout_incomplete"
            },
            "F2026-10-131: the second timeout on a tree must stop automatic requeues"
        );
        if expected_status == TaskStatus::Blocked {
            assert!(
                decision
                    .note
                    .as_deref()
                    .is_some_and(|note| !note.trim().is_empty()),
                "a blocked timeout must retain a reason"
            );
        }
        finalize_failed_run(&fixture);
        assert_eq!(
            task::get_task(fixture.runtime.stored(), &fixture.task_id)
                .unwrap()
                .status,
            expected_status
        );
    }
}

/// The reviewer's own partial commit changes the candidate tree on every
/// timeout, so the bound must key on the implementation tree beneath it
/// [ORB-14808].
fn reviewer_partial_repairs_do_not_renew_the_timeout_allowance() {
    let mut fixture = Fixture::new();
    let repo = fixture.repo.clone();
    add_origin(&fixture);
    let implementation_tree = git(&repo, &["rev-parse", "HEAD^{tree}"]);
    let mut candidate_trees = Vec::new();

    for (index, expected_status) in [TaskStatus::Backlog, TaskStatus::Blocked]
        .into_iter()
        .enumerate()
    {
        if index > 0 {
            start_fresh_run(&mut fixture);
        }
        // The reviewer timed out after writing a file it never committed.
        std::fs::write(
            repo.join(format!("reviewer-{index}.txt")),
            format!("partial repair {index}\n"),
        )
        .unwrap();
        let handoff = reviewer_timeout_handoff(&mut fixture);
        assert!(
            !handoff["partial_repair_commit"].is_null(),
            "the reviewer's file must be preserved as a partial-repair commit"
        );
        assert_eq!(handoff["implementation_tree"], implementation_tree);
        assert_ne!(handoff["candidate_tree"], implementation_tree);
        candidate_trees.push(handoff["candidate_tree"].clone());
        let decision = latest_decision(&fixture);
        assert_eq!(
            decision.to_status,
            Some(expected_status),
            "{index}: {decision:?}"
        );
        assert_eq!(
            decision.event,
            if expected_status == TaskStatus::Blocked {
                "review_timeout_requeue_exhausted"
            } else {
                "review_timeout_incomplete"
            },
            "ORB-14808: a second timeout on one implementation tree must block even when \
             each timeout committed different partial reviewer repairs"
        );
        finalize_failed_run(&fixture);
    }
    assert_ne!(
        candidate_trees[0], candidate_trees[1],
        "the fixture must exercise distinct partial-repair trees"
    );
}

fn named_external_checks_hold_until_every_matching_result_and_log_arrives() {
    for verdict in ["incomplete", "changes_required"] {
        let mut fixture =
            Fixture::new_with_required_commands(&["hosted windows", "native macos", "codeql"]);
        fixture.admit();
        let mut report = interrupted_report(&fixture);
        let requirements = json!([
            {"kind": "hosted_ci", "name": "Windows CI job", "command": "hosted windows", "artifact": "evidence/windows.json"},
            {"kind": "native_os", "name": "macOS native run", "command": "native macos", "artifact": "evidence/macos.json"},
            {"kind": "codeql", "name": "Rust CodeQL extraction", "command": "codeql", "artifact": "evidence/codeql.json"},
        ]);
        report["verdict"] = json!(verdict);
        report["external_evidence"] = requirements.clone();
        for (index, command) in ["hosted windows", "native macos", "codeql"]
            .iter()
            .enumerate()
        {
            report["validation"].as_array_mut().unwrap().push(json!({
                "id": format!("V{}", index + 2),
                "command": command, "outcome": "not_run", "role": "required",
            }));
        }
        fixture.put_report(&report);
        run_review_pipeline(&fixture);
        let hold: ReviewEvidenceHold = serde_json::from_slice(
            &task::get_task_artifact(
                fixture.runtime.stored(),
                &fixture.task_id,
                REVIEW_EVIDENCE_HOLD_ARTIFACT,
            )
            .unwrap()
            .unwrap()
            .content,
        )
        .unwrap();
        let run = orbit_core::app::run::show_job_run(&fixture.runtime, &hold.run_id).unwrap();
        assert_eq!(
            run.state,
            JobRunState::Held,
            "ORB-14313: evidence holds must not fail delivery"
        );
        assert!(run.finished_at.is_some());
        let terminal_runs = orbit_core::app::run::list_job_runs_observed(
            fixture.runtime.host(),
            orbit_core::app::run::JobRunListParams {
                terminal_only: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            terminal_runs
                .iter()
                .any(|candidate| candidate.run_id == hold.run_id),
            "held delivery runs must appear in terminal-only history"
        );
        let wait = orbit_core::app::run::wait_pipeline_runs(
            &fixture.runtime,
            std::slice::from_ref(&hold.run_id),
            1,
            1,
            None,
        )
        .unwrap();
        assert_eq!(
            wait.results[0].status,
            orbit_core::app::run::PipelineWaitStatus::Held
        );
        assert!(wait.results[0].error.is_none());
        let reliability = orbit_core::app::run::pipeline_reliability(
            fixture.runtime.host(),
            &orbit_core::app::run::ReliabilityWindow::ending_at(
                "fixture",
                Utc::now() + chrono::Duration::seconds(1),
                chrono::Duration::minutes(10),
            ),
        )
        .unwrap();
        assert_eq!(reliability.job_runs.overall.held, 1);
        assert_eq!(reliability.job_runs.overall.failed, 0);
        assert_eq!(reliability.job_runs.overall.excluded(), 1);
        assert!(
            run.steps
                .iter()
                .all(|step| step.state != JobRunState::Failed)
        );
        let events = fixture
            .runtime
            .collect_run_audit_events(&hold.run_id)
            .unwrap();
        assert!(
            !events.iter().any(|event| matches!(
                event.raw["body_kind"].as_str(),
                Some("step_retry" | "step_recovery_attempted" | "final_recovery_attempted")
            )),
            "ORB-14313: evidence holds must bypass retry and both recovery stages"
        );
        let steps = fixture
            .runtime
            .collect_run_audit_steps(&hold.run_id)
            .unwrap();
        assert_eq!(
            steps.len(),
            2,
            "hold must stop before publication and failure handoff"
        );
        assert!(matches!(steps[1].outcome, Some(AuditStepOutcome::Held)));
        assert_eq!(
            task::get_task_history(fixture.runtime.stored(), &fixture.task_id)
                .unwrap()
                .last()
                .unwrap()
                .event,
            "review_awaiting_evidence"
        );
        orbit_core::app::run::execute_pipeline_run_worker(&fixture.runtime, &hold.run_id).unwrap();
        assert_eq!(
            orbit_core::app::run::show_job_run(&fixture.runtime, &hold.run_id)
                .unwrap()
                .state,
            JobRunState::Held
        );
        assert_eq!(
            task::get_task(fixture.runtime.stored(), &fixture.task_id)
                .unwrap()
                .status,
            TaskStatus::InProgress
        );
        assert!(
            orbit_core::test_support::EngineHost::new(&fixture.runtime)
                .run_deterministic(
                    "review_gate_admit",
                    &json!({}),
                    &fixture.input,
                    Default::default()
                )
                .is_err()
        );
        attach(&fixture, "unrelated.json", &json!({"outcome": "passed"}));
        for (index, requirement) in hold.requirements.iter().enumerate() {
            let log = format!("evidence/log-{index}.json");
            let mut evidence = json!({
                "schema_version": 1, "attempt_id": hold.attempt_id, "candidate": hold.candidate,
                "kind": requirement.kind, "name": requirement.name, "command": requirement.command,
                "outcome": "passed", "log_artifact": log,
            });
            if index == 0 {
                let candidate = evidence["candidate"].clone();
                evidence["candidate"]["tree"] = json!("different-tree");
                attach_as_operator(&fixture, &requirement.artifact, &evidence);
                attach_as_operator(
                    &fixture,
                    &log,
                    &json!({"captured_output": "passing external check"}),
                );
                assert_eq!(
                    task::get_task(fixture.runtime.stored(), &fixture.task_id)
                        .unwrap()
                        .status,
                    TaskStatus::InProgress
                );
                evidence["candidate"] = candidate;
            }
            if index + 1 == hold.requirements.len() {
                attach_as_operator(
                    &fixture,
                    &log,
                    &json!({"captured_output": "passing external check"}),
                );
                // All other requirements and this log are satisfied, so each
                // refusal exercises the changed field rather than a missing
                // prerequisite masking an incorrect evidence match.
                for (field, wrong) in [
                    ("kind", json!("native_os")),
                    ("command", json!("another check")),
                    ("schema_version", json!(2)),
                    ("outcome", json!("failed")),
                    ("log_artifact", json!("evidence/missing-log.json")),
                    ("log_artifact", json!(requirement.artifact)),
                    (
                        "log_artifact",
                        json!(format!(" {}/ ", requirement.artifact)),
                    ),
                    ("log_artifact", json!(REVIEW_EVIDENCE_HOLD_ARTIFACT)),
                    (
                        "log_artifact",
                        json!(format!(" {REVIEW_EVIDENCE_HOLD_ARTIFACT}")),
                    ),
                    ("log_artifact", json!(format!("{REVIEW_GATE_ARTIFACT}/"))),
                ] {
                    let mut invalid = evidence.clone();
                    invalid[field] = wrong;
                    attach_as_operator(&fixture, &requirement.artifact, &invalid);
                    assert_eq!(
                        task::get_task(fixture.runtime.stored(), &fixture.task_id)
                            .unwrap()
                            .status,
                        TaskStatus::InProgress,
                        "mismatched {field} must not satisfy the last requirement"
                    );
                }
            }
            attach_as_operator(&fixture, &requirement.artifact, &evidence);
            if index != 0 && index + 1 != hold.requirements.len() {
                assert_eq!(
                    task::get_task(fixture.runtime.stored(), &fixture.task_id)
                        .unwrap()
                        .status,
                    TaskStatus::InProgress,
                    "a result without its attached log cannot release the hold"
                );
                attach_as_operator(
                    &fixture,
                    &log,
                    &json!({"captured_output": "passing external check"}),
                );
            }
            assert_eq!(
                task::get_task(fixture.runtime.stored(), &fixture.task_id)
                    .unwrap()
                    .status,
                if index + 1 == hold.requirements.len() {
                    TaskStatus::Backlog
                } else {
                    TaskStatus::InProgress
                }
            );
        }
        // Receipt is a requeue, never review approval or PR publication.
        assert!(fixture.settle().is_err());
        assert_eq!(
            task::get_task_history(fixture.runtime.stored(), &fixture.task_id)
                .unwrap()
                .last()
                .unwrap()
                .event,
            "review_evidence_received"
        );
        // A new delivery run reviews the candidate afresh. Evidence receipt
        // itself neither approves it nor rewrites the incomplete certificate.
        // ORB-14328: a fresh reviewer saw a new commit on the evidenced tree,
        // then requested the same unavailable check under its new attempt.
        let mut command = crate::git_test_support::command();
        let committed = command
            .args(["commit", "--allow-empty", "-m", "same tree, fresh commit"])
            .current_dir(&fixture.repo)
            .output()
            .unwrap();
        assert!(committed.status.success(), "{committed:?}");
        let next_run = fresh_review(&mut fixture, &hold);
        let input = manifest(&fixture);
        assert_ne!(input.candidate.commit, hold.candidate.commit);
        assert_eq!(input.candidate.tree, hold.candidate.tree);
        assert_eq!(
            input.satisfied_external_evidence.len(),
            hold.requirements.len()
        );
        for requirement in &hold.requirements {
            let result = &input.satisfied_external_evidence[&requirement.artifact];
            assert_eq!(result.attempt_id, hold.attempt_id);
            assert_eq!(result.candidate, hold.candidate);
        }
        report["attempt_id"] = fixture.input["admission"]["attempt_id"].clone();
        // Names and result paths are locators, not evidence identity.
        report["external_evidence"][0]["name"] = json!("Renamed Windows job");
        report["external_evidence"][0]["artifact"] = json!("evidence/renamed-windows.json");
        fixture.put_report(&report);
        run_review_pipeline(&fixture);
        assert_eq!(
            orbit_core::app::run::show_job_run(&fixture.runtime, &next_run)
                .unwrap()
                .state,
            JobRunState::Success
        );
        assert_eq!(
            orbit_core::app::run::read_run_state(fixture.runtime.stored(), &next_run)
                .unwrap()
                .unwrap()
                .pipeline["review_gate_settle"]["gate"],
            "passed"
        );
        let certificate: ReviewCertificate = serde_json::from_slice(
            &task::get_task_artifact(
                fixture.runtime.stored(),
                &fixture.task_id,
                REVIEW_GATE_ARTIFACT,
            )
            .unwrap()
            .unwrap()
            .content,
        )
        .unwrap();
        assert_eq!(certificate.verdict, ReviewVerdict::Accept);
        assert_eq!(certificate.final_candidate, input.candidate);
        assert!(
            certificate.repair_commits.is_empty(),
            "an unchanged review must not mint a commit"
        );
        assert!(
            certificate
                .validation
                .iter()
                .all(|record| record.outcome == ValidationOutcome::Passed)
        );
    }
}

/// [ORB-15714] Admission's refusal for a held candidate whose named external
/// evidence has not arrived reaches the failure handoff under its typed code,
/// so the task stays held in progress instead of being blocked as an
/// escalation.
fn an_admission_refusal_for_missing_evidence_is_handed_off_as_a_hold() {
    let mut fixture = Fixture::new_with_required_commands(&["native macos"]);
    add_origin(&fixture);
    fixture.admit();
    let mut report = interrupted_report(&fixture);
    report["external_evidence"] = json!([{"kind": "native_os", "name": "macOS native run",
        "command": "native macos", "artifact": "evidence/macos.json"}]);
    report["validation"].as_array_mut().unwrap().push(
        json!({"id": "V2", "command": "native macos", "outcome": "not_run", "role": "required"}),
    );
    fixture.put_report(&report);
    run_review_pipeline(&fixture);
    assert!(
        task::get_task_artifact(
            fixture.runtime.stored(),
            &fixture.task_id,
            REVIEW_EVIDENCE_HOLD_ARTIFACT
        )
        .unwrap()
        .is_some()
    );

    let refused = orbit_core::test_support::EngineHost::new(&fixture.runtime)
        .run_deterministic(
            "review_gate_admit",
            &json!({}),
            &fixture.input,
            Default::default(),
        )
        .expect_err("the held candidate's evidence has not arrived");
    assert!(
        matches!(
            refused,
            DispatchError::ReviewGateRefused {
                refusal: ReviewGateRefusal::AwaitingEvidence,
                ..
            }
        ),
        "{refused}"
    );
    let handoff = review_gate_handoff(&fixture, "review_gate_admit", &refused, &Value::Null);
    assert_eq!(handoff["decision"], "awaiting_review_evidence", "{handoff}");
    assert_eq!(
        task::get_task(fixture.runtime.stored(), &fixture.task_id)
            .unwrap()
            .status,
        TaskStatus::InProgress
    );
}

fn received_external_evidence_does_not_cover_a_reviewer_repair_on_another_tree() {
    let mut fixture = Fixture::new_with_required_commands(&["native macos"]);
    fixture.admit();
    let mut report = interrupted_report(&fixture);
    report["external_evidence"] = json!([{
        "kind": "native_os", "name": "macOS run", "command": "native macos",
        "artifact": "evidence/macos.json",
    }]);
    report["validation"].as_array_mut().unwrap().push(json!({
        "id": "V2", "command": "native macos", "outcome": "not_run", "role": "required",
    }));
    fixture.put_report(&report);
    run_review_pipeline(&fixture);
    let hold: ReviewEvidenceHold = serde_json::from_slice(
        &task::get_task_artifact(
            fixture.runtime.stored(),
            &fixture.task_id,
            REVIEW_EVIDENCE_HOLD_ARTIFACT,
        )
        .unwrap()
        .unwrap()
        .content,
    )
    .unwrap();
    attach_as_operator(
        &fixture,
        "evidence/macos.json",
        &json!({
            "schema_version": 1, "attempt_id": hold.attempt_id, "candidate": hold.candidate,
            "kind": "native_os", "name": "macOS run", "command": "native macos",
            "outcome": "passed", "log_artifact": "evidence/macos-log.json",
        }),
    );
    attach_as_operator(
        &fixture,
        "evidence/macos-log.json",
        &json!({"output": "passed"}),
    );
    assert_eq!(
        task::get_task(fixture.runtime.stored(), &fixture.task_id)
            .unwrap()
            .status,
        TaskStatus::Backlog
    );
    let next_run = fresh_review(&mut fixture, &hold);
    assert_eq!(manifest(&fixture).satisfied_external_evidence.len(), 1);
    // The admission snapshot covers the old tree, but settlement must re-read
    // against the repaired tree before resolving the repeated requirement.
    std::fs::write(fixture.repo.join("candidate.txt"), "reviewer repaired\n").unwrap();
    report["attempt_id"] = fixture.input["admission"]["attempt_id"].clone();
    report["findings"] = json!([{
        "id": "F1", "severity": "high", "summary": "Repair candidate",
        "paths": ["candidate.txt"], "disposition": {"kind": "repaired"},
        "change": "Repaired candidate behavior",
    }]);
    fixture.put_report(&report);
    run_review_pipeline(&fixture);
    assert_eq!(
        orbit_core::app::run::show_job_run(&fixture.runtime, &next_run)
            .unwrap()
            .state,
        JobRunState::Held
    );
    let changed: ReviewEvidenceHold = serde_json::from_slice(
        &task::get_task_artifact(
            fixture.runtime.stored(),
            &fixture.task_id,
            REVIEW_EVIDENCE_HOLD_ARTIFACT,
        )
        .unwrap()
        .unwrap()
        .content,
    )
    .unwrap();
    assert_ne!(changed.candidate.tree, hold.candidate.tree);
    attach(
        &fixture,
        "unrelated.json",
        &json!({"output": "old evidence still attached"}),
    );
    assert_eq!(
        task::get_task(fixture.runtime.stored(), &fixture.task_id)
            .unwrap()
            .status,
        TaskStatus::InProgress
    );
    assert!(
        orbit_core::test_support::EngineHost::new(&fixture.runtime)
            .run_deterministic(
                "review_gate_admit",
                &json!({}),
                &fixture.input,
                Default::default(),
            )
            .is_err(),
        "a different tree must still wait for its own evidence"
    );
}

fn external_requirement_cannot_hide_a_reject_open_defect_or_failed_local_check() {
    for case in [
        "reject",
        "open_defect",
        "failed_check",
        "unnamed_check",
        "meaning_changed",
    ] {
        let mut fixture = Fixture::new();
        add_origin(&fixture);
        fixture.admit();
        let mut report = interrupted_report(&fixture);
        report["external_evidence"] = json!([{ "kind": "hosted_ci", "name": "Windows CI",
            "command": "hosted windows", "artifact": "evidence/windows.json" }]);
        report["validation"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": "V2", "command": "hosted windows", "outcome": "not_run"}));
        match case {
            "reject" => {
                report["verdict"] = json!("changes_required");
                report["findings"] = json!([{"id": "F1", "summary": "Wrong approach", "severity": "high", "disposition": "open"}]);
            }
            "open_defect" => {
                report["findings"] = json!([{"id": "F1", "summary": "Wrong approach", "severity": "high", "disposition": "open"}])
            }
            "failed_check" => report["validation"][0]["outcome"] = json!("failed"),
            "unnamed_check" => report["validation"]
                .as_array_mut()
                .unwrap()
                .push(json!({"id": "V3", "command": "local required", "outcome": "not_run"})),
            "meaning_changed" => {
                task::update_task_with_identity(
                    &fixture.runtime,
                    &fixture.task_id,
                    orbit_core::app::task::TaskUpdateParams {
                        description: Some("Changed intent".into()),
                        ..Default::default()
                    },
                    Some("codex".into()),
                    None,
                )
                .unwrap();
            }
            _ => unreachable!(),
        }
        fixture.put_report(&report);
        attach_as_operator(
            &fixture,
            "evidence/windows.json",
            &json!({
                "schema_version": 1, "attempt_id": fixture.input["admission"]["attempt_id"],
                "candidate": manifest(&fixture).candidate, "kind": "hosted_ci",
                "name": "Windows CI", "command": "hosted windows", "outcome": "passed",
                "log_artifact": "evidence/windows-log.json",
            }),
        );
        attach_as_operator(
            &fixture,
            "evidence/windows-log.json",
            &json!({"output": "passed"}),
        );
        let refused = fixture.settle().unwrap_err();
        assert!(
            matches!(
                refused,
                DispatchError::ReviewGateRefused {
                    refusal: ReviewGateRefusal::Blocked,
                    ..
                }
            ),
            "{case}: {refused}"
        );
        assert!(
            task::get_task_artifact(
                fixture.runtime.stored(),
                &fixture.task_id,
                REVIEW_EVIDENCE_HOLD_ARTIFACT
            )
            .unwrap()
            .is_none(),
            "{case}"
        );
        let handoff = review_gate_handoff(
            &fixture,
            "review_gate_settle",
            &refused,
            &fixture.input["admission"],
        );
        assert_eq!(
            handoff["decision"], "blocked_review_gate",
            "{case}: {handoff}"
        );
        assert_eq!(
            task::get_task(fixture.runtime.stored(), &fixture.task_id)
                .unwrap()
                .status,
            TaskStatus::Blocked,
            "{case}"
        );
        let note = latest_decision(&fixture).note.unwrap();
        assert!(
            note.contains("substantive review escalation"),
            "{case}: {note}"
        );
    }
}

fn a_late_review_handoff_cannot_overwrite_an_operator_block() {
    let fixture = Fixture::new();
    task::force_update_task_with_identity(
        &orbit_core::runtime::with_actor(
            fixture.runtime.clone(),
            orbit_core::runtime::context::ActorIdentity::human("human:operator"),
        ),
        &fixture.task_id,
        orbit_core::app::task::TaskUpdateParams {
            status: Some(TaskStatus::Blocked),
            comment: Some("Operator holds delivery".into()),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    let refused = RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(&fixture.runtime),
        &fixture.task_id,
        TaskAutomationUpdate {
            expected_status: Some(TaskStatus::InProgress),
            status: Some(TaskStatus::Backlog),
            status_event: Some("review_timeout_incomplete".into()),
            ..Default::default()
        },
    );
    assert!(refused.is_err());
    assert_eq!(
        task::get_task(fixture.runtime.stored(), &fixture.task_id)
            .unwrap()
            .status,
        TaskStatus::Blocked
    );
    assert!(
        task::get_task_history(fixture.runtime.stored(), &fixture.task_id)
            .unwrap()
            .iter()
            .all(|entry| entry.event != "review_timeout_incomplete")
    );
}

/// A before-PR reviewer that exits cleanly with only its initial placeholder
/// report leaves its review unspent, and the handoff blocks delivery without
/// calling the missing verdict an escalation [ORB-15130].
fn an_abandoned_before_pr_review_is_released_and_the_handoff_says_so() {
    let mut fixture = Fixture::new();
    add_origin(&fixture);
    fixture.admit();
    RunLifecycle::mark_job_run_running(
        &orbit_core::test_support::EngineHost::new(&fixture.runtime),
        fixture.input["job_run_id"].as_str().unwrap(),
        Utc::now(),
        std::process::id(),
    )
    .unwrap();
    attach(
        &fixture,
        REVIEW_REPORT_ARTIFACT,
        &json!({
            "schema_version": 1, "attempt_id": fixture.input["admission"]["attempt_id"],
            "verdict": "incomplete", "summary": "Review still running; validation not yet complete.",
            "findings": [], "validation": [],
        }),
    );
    let refused = fixture
        .settle()
        .expect_err("an abandoned review settles no verdict");
    assert!(
        matches!(
            refused,
            DispatchError::ReviewGateRefused {
                refusal: ReviewGateRefusal::Abandoned,
                ..
            }
        ),
        "{refused}"
    );
    let ledger = fixture
        .runtime
        .sqlite_store()
        .unwrap()
        .read()
        .and_then(|snapshot| {
            snapshot.review().ledger(
                &fixture.runtime.workspace_id().unwrap(),
                fixture.input["admission"]["lineage_key"].as_str().unwrap(),
            )
        })
        .unwrap()
        .unwrap();
    let attempt = &ledger.attempts[0];
    assert!(attempt.released_at.is_some());
    assert!(!ledger.reviewed(&attempt.candidate, &attempt.task_meaning_digest));

    let handoff = review_gate_handoff(
        &fixture,
        "review_gate_settle",
        &refused,
        &fixture.input["admission"],
    );
    assert_eq!(handoff["decision"], "blocked_review_gate", "{handoff}");
    assert_eq!(
        task::get_task(fixture.runtime.stored(), &fixture.task_id)
            .unwrap()
            .status,
        TaskStatus::Blocked
    );
    let note = latest_decision(&fixture).note.unwrap();
    assert!(
        note.contains("review is not spent") && !note.contains("substantive review escalation"),
        "{note}"
    );
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    the_manifest_advertises_the_deadline_the_host_hands_the_reviewer_scenarios,
    the_manifest_advertises_the_deadline_the_host_hands_the_reviewer,
    timeout_retains_partial_report_and_budget_and_resumes_the_same_review,
    fresh_run_timeouts_are_bounded_by_task_and_tree_not_commit_or_lineage,
    reviewer_partial_repairs_do_not_renew_the_timeout_allowance
);

crate::scenario_table!(
    named_external_checks_hold_until_every_matching_result_and_log_arrives_scenarios,
    named_external_checks_hold_until_every_matching_result_and_log_arrives,
    an_admission_refusal_for_missing_evidence_is_handed_off_as_a_hold,
    received_external_evidence_does_not_cover_a_reviewer_repair_on_another_tree
);

crate::scenario_table!(
    external_requirement_cannot_hide_a_reject_open_defect_or_failed_local_check_scenarios,
    external_requirement_cannot_hide_a_reject_open_defect_or_failed_local_check,
    a_late_review_handoff_cannot_overwrite_an_operator_block,
    an_abandoned_before_pr_review_is_released_and_the_handoff_says_so
);
