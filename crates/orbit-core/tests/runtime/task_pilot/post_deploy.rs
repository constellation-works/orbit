//! A pilot's typed `post_deploy` finding holds no admission, and lets an
//! owner run's implementer hand that criterion off as owed after deploy: the
//! delivery settles in review, task show lists the owed criterion, and only
//! an operator's evidenced record of it lets completion reach `done`. An
//! owed claim for any other criterion is refused.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_core::app::task;
use orbit_core::app::task::{FinalRecoveryCompletion, FinalRecoveryOutcome, FinalRecoveryRequest};
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_engine::HostEnvironment;
use orbit_engine::RunLifecycle;
use orbit_engine::TaskActivityUpdate;
use orbit_engine::TaskAutomationUpdate;
use orbit_types::desktop::{
    DesktopCriterionOutcome, DesktopReviewDecision, DesktopReviewVerdict, DesktopTaskOperation,
    DesktopTaskRequest,
};
use orbit_types::task::{Task, TaskComplexity, TaskDecision, TaskStatus};
use orbit_types::tool::{McpCapability, ToolSessionContext};
use orbit_types::workflow::{
    JobRunState, OwedCriterion, POST_DEPLOY_OWED_EVENT, POST_DEPLOY_RECORDED_EVENT,
    PostDeployOutcome, PostDeployOwed, PostDeployResult,
};
use serde_json::{Value, json};

use super::Workspace;

const HOST: &str = "dk-server-2";

const COMMAND: &str = "orbit-latency --samples 20 /api/workflows/auto/readiness";

const RUN: &str = "jrun-post-deploy-fixture";

fn backlog_task(workspace: &Workspace) -> Task {
    task::add_task(
        &workspace.runtime,
        TaskAddParams {
            title: "Readiness latency".into(),
            description: "Repair the README fixture.".into(),
            acceptance_criteria: vec![
                "The readiness handler issues one store read.".into(),
                "The deployed dashboard's readiness p95 is at most 150 ms.".into(),
            ],
            plan: "Inspect README.md.".into(),
            status: Some(TaskStatus::Backlog),
            complexity: TaskComplexity::Low,
            context_files: vec!["file:README.md".into()],
            ..Default::default()
        },
    )
    .unwrap()
}

/// Apply one assessment carrying `post_deploy` through the routine
/// prepare/apply actions.
fn apply(workspace: &Workspace, task: &Task, post_deploy: Value) -> Value {
    apply_with_warnings(workspace, task, post_deploy, json!([]))
}

/// [`apply`] with the agent's own `utility_warnings`.
fn apply_with_warnings(
    workspace: &Workspace,
    task: &Task,
    post_deploy: Value,
    utility_warnings: Value,
) -> Value {
    let prepared = workspace.prepare(&[&task.id]);
    workspace.action(
        "apply_task_pilot_results",
        json!({
            "workspace_path": workspace.repo, "prepared": prepared,
            "results": [{"partition_index": 0, "task_ids": [task.id], "tasks": [{
                "task_id": task.id,
                "context_files_after": ["file:README.md"],
                "disposition": "selectors", "recommended_crew": "fixture",
                "recommended_complexity": "low", "confidence": "high",
                "assessment_rationale": "README.md contains the affected material.",
                "validation_approach": "Exercise delivery settlement.",
                "evidence_gaps": [], "reassessment_triggers": [], "blocked_by": [],
                "adr_conflicts": [], "utility_warnings": utility_warnings,
                "surface_warnings": [],
                "duplicate_of": null, "already_landed": null,
                "post_deploy": post_deploy,
            }]}],
        }),
    )
}

fn latency_after_deploy() -> Value {
    json!([{
        "criterion": 2, "host": HOST, "command": COMMAND,
        "evidence": "Only the deployed orbit-web on the host serves the live dashboard.",
    }])
}

fn owed(criterion: usize, host: &str) -> OwedCriterion {
    OwedCriterion {
        criterion,
        host: host.into(),
        command: COMMAND.into(),
        target: "p95 <= 150 ms".into(),
        candidate_evidence: "The candidate's handler issued one store read.".into(),
    }
}

fn in_review(workspace: &Workspace, task: &Task) {
    for status in [TaskStatus::InProgress, TaskStatus::Review] {
        orbit_core::test_support::EngineHost::new(&workspace.runtime)
            .apply_task_automation_update(
                &task.id,
                TaskAutomationUpdate {
                    status: Some(status),
                    ..Default::default()
                },
            )
            .unwrap();
    }
}

fn complete(workspace: &Workspace, task: &Task) -> Value {
    orbit_engine::execute_deterministic_action(
        &orbit_core::test_support::EngineHost::new(&workspace.runtime),
        "task_complete",
        &json!({}),
        &json!({"run_id": RUN, "task_id": task.id}),
        false,
        &Default::default(),
        None,
    )
    .unwrap()
}

fn show(workspace: &Workspace, task: &Task) -> Value {
    orbit_core::adapter::tool_execution::run_tool(
        &workspace.runtime,
        "orbit.task.show",
        json!({"id": task.id}),
    )
    .unwrap()
}

fn record(workspace: &Workspace, task: &Task, comment: &str) -> Result<(), OrbitError> {
    task::update_task_as_human(
        &workspace.runtime,
        &task.id,
        TaskUpdateParams {
            comment: Some(comment.into()),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .map(|_| ())
}

fn a_post_deploy_finding_is_recorded_without_holding_admission() {
    let workspace = Workspace::new();
    let task = backlog_task(&workspace);
    let applied = apply(&workspace, &task, latency_after_deploy());
    assert_eq!(applied["status"], "succeeded", "{applied}");
    let comments = task::get_task_comments(workspace.runtime.stored(), &task.id).unwrap();
    let audit: Value = super::pilot_audit(&workspace.runtime, &task.id, comments.last().unwrap());
    assert_eq!(
        audit["post_deploy"]["requirements"],
        json!([{"criterion": 2, "host": HOST, "command": COMMAND}]),
        "{audit}"
    );
    assert!(audit["native_os_hold"].is_null(), "{audit}");
    let backlog = workspace.action("list_backlog_tasks", json!({"task_ids": [task.id]}));
    assert!(
        backlog["task_ids"]
            .as_array()
            .unwrap()
            .contains(&json!(task.id)),
        "a post-deploy finding holds no admission: {backlog}"
    );

    // A finding that names no host or measurement command, or a criterion
    // the task lacks, is refused at apply.
    for malformed in [
        json!([{"criterion": 2, "command": COMMAND, "evidence": "Live latency."}]),
        json!([{"criterion": 2, "host": HOST, "evidence": "Live latency."}]),
        json!([{"criterion": 3, "host": HOST, "command": COMMAND, "evidence": "Live."}]),
    ] {
        let refused = apply(&workspace, &task, malformed.clone());
        assert_ne!(refused["status"], "succeeded", "{malformed}: {refused}");
    }
}

fn a_typed_post_deploy_manual_qa_criterion_adds_no_multi_host_warning() {
    let workspace = Workspace::new();
    let task = task::add_task(
        &workspace.runtime,
        TaskAddParams {
            title: "Dashboard routing".into(),
            description: "Repair the README fixture.".into(),
            acceptance_criteria: vec![
                concat!(
                    "After deployment to dk-server-2, manual dashboard QA with a second ",
                    "registered host confirms routing."
                )
                .into(),
                "Before delivery, manual dashboard QA with another host confirms routing.".into(),
            ],
            plan: "Inspect README.md.".into(),
            status: Some(TaskStatus::Backlog),
            complexity: TaskComplexity::Low,
            context_files: vec!["file:README.md".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let typed = json!([{
        "criterion": 1, "host": HOST, "command": COMMAND,
        "evidence": "Only the deployed dashboard on the host can route to a second host.",
    }]);
    // The pilot prompt's multi-host rule can make the agent hold both criteria.
    let agent_warnings = json!([
        {
            "text": concat!(
                "Criterion 1 requires manual QA with a second registered host, ",
                "which the single-host lane cannot supply."
            ),
            "holds_promotion": true,
        },
        {
            // The host's `2` is no criterion number, so this still names only criterion 1.
            "text": concat!(
                "Criterion 1 requires manual QA on dk-server-2 with a second registered host, ",
                "which the single-host lane cannot supply."
            ),
            "holds_promotion": true,
        },
        {
            "text": concat!(
                "Criterion 2 requires manual QA with another host, ",
                "which the single-host lane cannot supply."
            ),
            "holds_promotion": true,
        },
    ]);
    let applied = apply_with_warnings(&workspace, &task, typed, agent_warnings);
    assert_eq!(applied["status"], "succeeded", "{applied}");
    let comments = task::get_task_comments(workspace.runtime.stored(), &task.id).unwrap();
    let audit: Value = super::pilot_audit(&workspace.runtime, &task.id, comments.last().unwrap());
    assert_eq!(
        audit["post_deploy"]["requirements"],
        json!([{"criterion": 1, "host": HOST, "command": COMMAND}]),
        "{audit}"
    );
    let warnings = audit["assessment"]["utility_warnings"].to_string();
    assert!(
        !warnings.contains("Criterion 1 "),
        "the typed post-deploy criterion must add no admission warning: {audit}"
    );
    assert!(
        warnings.contains("Criterion 2 requires manual QA"),
        "the pre-delivery multi-host criterion must still hold: {audit}"
    );
}

fn a_mixed_multi_host_warning_keeps_holding_for_its_pre_delivery_criterion() {
    let workspace = Workspace::new();
    let task = task::add_task(
        &workspace.runtime,
        TaskAddParams {
            title: "Dashboard host routing".into(),
            description: "Repair the README fixture.".into(),
            acceptance_criteria: vec![
                concat!(
                    "After deployment to dk-server-2, manual dashboard QA with a second ",
                    "registered host confirms routing."
                )
                .into(),
                // Not literal manual QA, so attach cannot recreate its warning.
                "Before delivery, select a real remote host in the picker and confirm routing."
                    .into(),
            ],
            plan: "Inspect README.md.".into(),
            status: Some(TaskStatus::Backlog),
            complexity: TaskComplexity::Low,
            context_files: vec!["file:README.md".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let typed = json!([{
        "criterion": 1, "host": HOST, "command": COMMAND,
        "evidence": "Only the deployed dashboard on the host can route to a second host.",
    }]);
    // Warnings naming the post-deploy criterion and the pre-delivery one must
    // keep holding, even though the first number alone names only criterion 1.
    let agent_warnings = json!([
        {
            "text": concat!(
                "Criterion 1 and criterion 2 require multi-host QA that this lane ",
                "cannot perform."
            ),
            "holds_promotion": true,
        },
        {
            "text": "Criterion 1 and 2 need a real remote host, which the lane cannot supply.",
            "holds_promotion": true,
        },
    ]);
    let applied = apply_with_warnings(&workspace, &task, typed, agent_warnings);
    assert_eq!(applied["status"], "succeeded", "{applied}");
    let comments = task::get_task_comments(workspace.runtime.stored(), &task.id).unwrap();
    let audit: Value = super::pilot_audit(&workspace.runtime, &task.id, comments.last().unwrap());
    let warnings = audit["assessment"]["utility_warnings"].to_string();
    assert!(
        warnings.contains("Criterion 1 and criterion 2 require multi-host QA"),
        "a warning naming a pre-delivery criterion must keep holding: {audit}"
    );
    assert!(
        warnings.contains("Criterion 1 and 2 need a real remote host"),
        "a bare-number warning naming a pre-delivery criterion must keep holding: {audit}"
    );
}

fn a_mixed_multi_host_warning_with_oxford_comma_keeps_holding_for_its_pre_delivery_criterion() {
    let workspace = Workspace::new();
    let task = task::add_task(
        &workspace.runtime,
        TaskAddParams {
            title: "Dashboard host routing".into(),
            description: "Repair the README fixture.".into(),
            acceptance_criteria: vec![
                concat!(
                    "After deployment to dk-server-2, manual dashboard QA with a second ",
                    "registered host confirms routing."
                )
                .into(),
                concat!(
                    "After deployment to dk-server-2, manual dashboard QA with another ",
                    "host confirms export."
                )
                .into(),
                // Not literal manual QA, so attach cannot recreate its warning.
                "Before delivery, select a real remote host in the picker and confirm routing."
                    .into(),
            ],
            plan: "Inspect README.md.".into(),
            status: Some(TaskStatus::Backlog),
            complexity: TaskComplexity::Low,
            context_files: vec!["file:README.md".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let typed = json!([
        {
            "criterion": 1, "host": HOST, "command": COMMAND,
            "evidence": "Only the deployed dashboard on the host can route to a second host.",
        },
        {
            "criterion": 2, "host": HOST, "command": COMMAND,
            "evidence": "Only the deployed dashboard on the host can export to another host.",
        },
    ]);
    // The Oxford-comma list names criteria 1, 2, and 3: criteria 1 and 2 are
    // post-deploy, but criterion 3 is pre-delivery, so the warning must keep
    // holding. A comma list naming only the post-deploy criteria must clear,
    // and the host's `2` names no criterion.
    let agent_warnings = json!([
        {
            "text": concat!(
                "Criteria 1, 2, and 3 require multi-host QA that this lane ",
                "cannot perform."
            ),
            "holds_promotion": true,
        },
        {
            "text": "Criteria 1, 2 need multi-host QA that this lane cannot perform.",
            "holds_promotion": true,
        },
        {
            "text": concat!(
                "Criteria 1, 2, and 3 need a real remote host on dk-server-2, ",
                "which the lane cannot supply."
            ),
            "holds_promotion": true,
        },
    ]);
    let applied = apply_with_warnings(&workspace, &task, typed, agent_warnings);
    assert_eq!(applied["status"], "succeeded", "{applied}");
    let comments = task::get_task_comments(workspace.runtime.stored(), &task.id).unwrap();
    let audit: Value = super::pilot_audit(&workspace.runtime, &task.id, comments.last().unwrap());
    let warnings = audit["assessment"]["utility_warnings"].to_string();
    assert!(
        warnings.contains("Criteria 1, 2, and 3 require multi-host QA"),
        "an Oxford-comma warning naming a pre-delivery criterion must keep holding: {audit}"
    );
    assert!(
        warnings.contains("Criteria 1, 2, and 3 need a real remote host on dk-server-2"),
        "a host digit outside the criterion list names no criterion: {audit}"
    );
    assert!(
        !warnings.contains("Criteria 1, 2 need multi-host QA"),
        "a warning naming only post-deploy criteria must clear: {audit}"
    );
}

fn an_owed_post_deploy_criterion_settles_in_review_until_an_operator_records_it() {
    let workspace = Workspace::new();
    let task = backlog_task(&workspace);
    let applied = apply(&workspace, &task, latency_after_deploy());
    assert_eq!(applied["status"], "succeeded", "{applied}");
    in_review(&workspace, &task);

    // Only the criterion the pilot typed, on its host, may be owed. Every
    // other unmet criterion still fails the implementer's step.
    for refused in [vec![owed(1, HOST)], vec![owed(2, "another-host")]] {
        let error = HostEnvironment::admit_owed_criteria(
            &orbit_core::test_support::EngineHost::new(&workspace.runtime),
            &task.id,
            RUN,
            &refused,
        )
        .unwrap_err();
        assert!(matches!(error, OrbitError::PolicyDenied(_)), "{error}");
    }
    assert!(show(&workspace, &task).get("owed_criteria").is_none());
    HostEnvironment::admit_owed_criteria(
        &orbit_core::test_support::EngineHost::new(&workspace.runtime),
        &task.id,
        RUN,
        &[owed(2, HOST)],
    )
    .unwrap();
    let expected_owed = PostDeployOwed {
        run_id: RUN.into(),
        criteria: vec![owed(2, HOST)],
    };
    let owed_entry = task::get_task_history(workspace.runtime.stored(), &task.id)
        .unwrap()
        .into_iter()
        .rev()
        .find(|entry| entry.event == POST_DEPLOY_OWED_EVENT)
        .expect("admitted owed history entry");
    assert_eq!(
        owed_entry.decision,
        Some(TaskDecision::PostDeployOwed(expected_owed.clone()))
    );
    assert_eq!(
        owed_entry.note,
        Some(serde_json::to_string(&expected_owed).unwrap())
    );

    let refused = task::settle_externally_merged_task(&workspace.runtime, &task.id)
        .expect_err("an external merge cannot discharge an owed host measurement");
    assert!(
        refused.to_string().contains("post-deploy met record"),
        "{refused}"
    );
    assert!(
        task::settle_externally_merged_tasks(&workspace.runtime)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        task::get_task(workspace.runtime.stored(), &task.id)
            .unwrap()
            .status,
        TaskStatus::Review
    );

    let completion = complete(&workspace, &task);
    assert_eq!(
        completion["owed_task_ids"],
        json!([task.id]),
        "{completion}"
    );
    assert_eq!(completion["completed_task_ids"], json!([]), "{completion}");
    let shown = show(&workspace, &task);
    assert_eq!(shown["status"], "review", "{shown}");
    assert_eq!(shown["owed_criteria"][0]["criterion"], 2, "{shown}");
    assert_eq!(shown["owed_criteria"][0]["state"], "owed", "{shown}");
    assert_eq!(shown["owed_criteria"][0]["host"], HOST, "{shown}");
    assert_eq!(shown["owed_criteria"][0]["command"], COMMAND, "{shown}");
    assert_eq!(
        shown["owed_criteria"][0]["target"], "p95 <= 150 ms",
        "{shown}"
    );

    // An agent's comment of the same shape records nothing; an operator's
    // record needs evidence and an owed criterion.
    task::update_task_with_identity(
        &workspace.runtime,
        &task.id,
        TaskUpdateParams {
            comment: Some("post-deploy: met 2\nThe agent says it is fast.".into()),
            ..Default::default()
        },
        Some("codex".into()),
        Some("gpt-6.1-sol".into()),
    )
    .unwrap();
    assert!(record(&workspace, &task, "post-deploy: met 2").is_err());
    assert!(record(&workspace, &task, "post-deploy: met 1\nMeasured.").is_err());
    assert_eq!(show(&workspace, &task)["owed_criteria"][0]["state"], "owed");
    assert_eq!(
        complete(&workspace, &task)["owed_task_ids"],
        json!([task.id])
    );

    record(
        &workspace,
        &task,
        "post-deploy: met 2\nMeasured p95 121 ms over 20 paced samples on the host.",
    )
    .unwrap();
    let shown = show(&workspace, &task);
    assert_eq!(shown["owed_criteria"][0]["state"], "met", "{shown}");
    assert_eq!(shown["owed_criteria"][0]["recorded_by"], "human:fixture");
    let expected_result = PostDeployResult {
        criterion: 2,
        outcome: PostDeployOutcome::Met,
        evidence: "Measured p95 121 ms over 20 paced samples on the host.".into(),
    };
    let recorded_entry = task::get_task_history(workspace.runtime.stored(), &task.id)
        .unwrap()
        .into_iter()
        .rev()
        .find(|entry| entry.event == POST_DEPLOY_RECORDED_EVENT)
        .expect("recorded post-deploy result history entry");
    assert_eq!(
        recorded_entry.decision,
        Some(TaskDecision::PostDeployResult(expected_result.clone()))
    );
    assert_eq!(
        recorded_entry.note,
        Some(serde_json::to_string(&expected_result).unwrap())
    );
    let shown_history = shown["history"].as_array().expect("raw history array");
    assert!(shown_history.iter().any(|entry| {
        entry["event"] == POST_DEPLOY_OWED_EVENT && entry["decision"]["kind"] == "post_deploy_owed"
    }));
    assert!(shown_history.iter().any(|entry| {
        entry["event"] == POST_DEPLOY_RECORDED_EVENT
            && entry["decision"]["kind"] == "post_deploy_result"
    }));
    let completion = complete(&workspace, &task);
    assert_eq!(
        completion["completed_task_ids"],
        json!([task.id]),
        "{completion}"
    );
    assert_eq!(show(&workspace, &task)["status"], "done");
}

fn a_reused_candidate_keeps_its_previous_runs_post_deploy_obligation() {
    let workspace = Workspace::new();
    let task = backlog_task(&workspace);
    let applied = apply(&workspace, &task, latency_after_deploy());
    assert_eq!(applied["status"], "succeeded", "{applied}");
    in_review(&workspace, &task);
    HostEnvironment::admit_owed_criteria(
        &orbit_core::test_support::EngineHost::new(&workspace.runtime),
        &task.id,
        "jrun-previous-delivery",
        &[owed(2, HOST)],
    )
    .unwrap();

    // candidate_resume may reuse the previous candidate without running an
    // implementer, so the fresh run has no owed event of its own.
    let completion = complete(&workspace, &task);
    assert_eq!(
        completion["owed_task_ids"],
        json!([task.id]),
        "completion must retain the reused candidate's unresolved obligation: {completion}"
    );
    assert_eq!(show(&workspace, &task)["status"], "review");

    record(&workspace, &task, "post-deploy: failed 2\np95 was 180 ms.").unwrap();
    assert_eq!(
        show(&workspace, &task)["owed_criteria"][0]["state"],
        "failed"
    );
    assert_eq!(
        complete(&workspace, &task)["owed_task_ids"],
        json!([task.id])
    );

    record(
        &workspace,
        &task,
        "post-deploy: met 2\np95 was 121 ms after repair.",
    )
    .unwrap();
    assert_eq!(
        complete(&workspace, &task)["completed_task_ids"],
        json!([task.id])
    );
}

fn unreadable_newest_post_deploy_history_refuses_completion_and_show() {
    let workspace = Workspace::new();
    let task = backlog_task(&workspace);
    in_review(&workspace, &task);
    let history = [
        r#"{"run_id":"old","criteria":[]}"#,
        r#"{"run_id":"new","criteria":[],"future":true}"#,
    ]
    .into_iter()
    .map(|note| {
        orbit_types::task::TaskHistoryEntry::new(
            Utc::now(),
            "system",
            orbit_types::workflow::POST_DEPLOY_OWED_EVENT,
        )
        .with_note(Some(note.into()))
    })
    .collect();
    RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(&workspace.runtime),
        &task.id,
        TaskAutomationUpdate {
            append_history: history,
            ..Default::default()
        },
    )
    .unwrap();
    for result in [
        attempt_completion(&workspace, &task, CompletionBoundary::Automation),
        orbit_core::adapter::tool_execution::run_tool(
            &workspace.runtime,
            "orbit.task.show",
            json!({"id": task.id}),
        )
        .map(|_| ()),
        record(&workspace, &task, "post-deploy: met 1\nMeasured."),
    ] {
        let error = result
            .expect_err("unreadable newest history must never use the old all-met declaration");
        assert!(
            error
                .to_string()
                .contains("newest post-deploy owed declaration"),
            "{error}"
        );
    }
    assert_eq!(
        task::get_task(workspace.runtime.stored(), &task.id)
            .unwrap()
            .status,
        TaskStatus::Review
    );
}

fn legacy_note_only_post_deploy_history_matches_typed_completion_and_show() {
    let workspace = Workspace::new();
    let task = backlog_task(&workspace);
    in_review(&workspace, &task);
    let legacy_owed = PostDeployOwed {
        run_id: RUN.into(),
        criteria: vec![owed(2, HOST)],
    };
    RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(&workspace.runtime),
        &task.id,
        TaskAutomationUpdate {
            append_history: vec![
                orbit_types::task::TaskHistoryEntry::new(
                    Utc::now(),
                    "system",
                    POST_DEPLOY_OWED_EVENT,
                )
                .with_note(Some(serde_json::to_string(&legacy_owed).unwrap())),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    let shown = show(&workspace, &task);
    assert_eq!(shown["owed_criteria"][0]["criterion"], 2, "{shown}");
    assert_eq!(shown["owed_criteria"][0]["state"], "owed", "{shown}");
    assert_eq!(shown["owed_criteria"][0]["host"], HOST, "{shown}");
    assert_eq!(
        complete(&workspace, &task)["owed_task_ids"],
        json!([task.id])
    );

    let legacy_met = PostDeployResult {
        criterion: 2,
        outcome: PostDeployOutcome::Met,
        evidence: "Legacy operator measurement p95 118 ms.".into(),
    };
    RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(&workspace.runtime),
        &task.id,
        TaskAutomationUpdate {
            append_history: vec![
                orbit_types::task::TaskHistoryEntry::new(
                    Utc::now(),
                    "human:fixture",
                    POST_DEPLOY_RECORDED_EVENT,
                )
                .with_note(Some(serde_json::to_string(&legacy_met).unwrap())),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    let shown = show(&workspace, &task);
    assert_eq!(shown["owed_criteria"][0]["state"], "met", "{shown}");
    assert_eq!(shown["owed_criteria"][0]["recorded_by"], "human:fixture");
    assert_eq!(
        complete(&workspace, &task)["completed_task_ids"],
        json!([task.id])
    );
    assert_eq!(show(&workspace, &task)["status"], "done");
}

fn post_deploy_operator_measurements_do_not_hold_candidate_admission() {
    let workspace = Workspace::new();
    let task = backlog_task(&workspace);
    let post_deploy = "After deploy, run the live evaluation with `orbit.pipeline.invoke`.";
    let task = task::update_task_as_human(
        &workspace.runtime,
        &task.id,
        TaskUpdateParams {
            acceptance_criteria: Some(vec![
                "The readiness handler issues one store read.".into(),
                post_deploy.into(),
            ]),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .unwrap();
    let applied = apply(&workspace, &task, latency_after_deploy());
    assert_eq!(applied["status"], "succeeded", "{applied}");
    RunLifecycle::admit_task_for_workflow(
        &orbit_core::test_support::EngineHost::new(&workspace.runtime),
        &task.id,
        "worktree_setup",
    )
    .expect("an operator measurement owed after deploy must not hold candidate admission");
    let backlog = workspace.action("list_backlog_tasks", json!({"task_ids": [task.id]}));
    assert!(
        backlog["task_ids"]
            .as_array()
            .unwrap()
            .contains(&json!(task.id)),
        "{backlog}"
    );

    // The same operator tool in an ordinary criterion must still hold the
    // candidate: typing criterion 2 never exempts criterion 1. Successful
    // admission moved this task in progress; return it for reassessment.
    let task = task::update_task_as_human(
        &workspace.runtime,
        &task.id,
        TaskUpdateParams {
            status: Some(TaskStatus::Backlog),
            acceptance_criteria: Some(vec![
                "Run the live evaluation with `orbit.pipeline.invoke`.".into(),
                post_deploy.into(),
            ]),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .unwrap();
    let applied = apply(&workspace, &task, latency_after_deploy());
    assert_eq!(applied["status"], "succeeded", "{applied}");
    let error = RunLifecycle::admit_task_for_workflow(
        &orbit_core::test_support::EngineHost::new(&workspace.runtime),
        &task.id,
        "worktree_setup",
    )
    .expect_err("an ordinary operator requirement must still hold candidate admission");
    assert!(
        error
            .to_string()
            .contains("criterion 1 requires `orbit.pipeline.invoke`"),
        "{error}"
    );
    let backlog = workspace.action("list_backlog_tasks", json!({"task_ids": [task.id]}));
    assert!(
        !backlog["task_ids"]
            .as_array()
            .unwrap()
            .contains(&json!(task.id)),
        "{backlog}"
    );
}

/// Every completion boundary must preserve an owed or failed measurement,
/// even when a successful stopped delivery and summary already prove the work.
#[derive(Clone, Copy, Debug)]
enum CompletionBoundary {
    AgentTool,
    Approval,
    Desktop,
    Activity,
    Automation,
    FinalRecovery,
}

fn stopped_delivery_owing_measurement(workspace: &Workspace) -> Task {
    let task = backlog_task(workspace);
    assert_eq!(
        apply(workspace, &task, latency_after_deploy())["status"],
        "succeeded"
    );
    in_review(workspace, &task);
    let run = workspace
        .jobs
        .insert_job_run("task_pr_pipeline", 1, Utc::now(), None, None)
        .unwrap();
    workspace
        .jobs
        .mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
        .unwrap();
    workspace
        .jobs
        .finalize_job_run(&run.run_id, JobRunState::Success, Utc::now(), None)
        .unwrap();
    let task = task::update_task_with_identity(
        &workspace.runtime,
        &task.id,
        TaskUpdateParams {
            job_run_id: Some(Some(run.run_id.clone())),
            execution_summary: Some("Candidate delivered; host measurement remains owed.".into()),
            ..Default::default()
        },
        Some("codex".into()),
        Some("gpt-6.1-sol".into()),
    )
    .unwrap();
    HostEnvironment::admit_owed_criteria(
        &orbit_core::test_support::EngineHost::new(&workspace.runtime),
        &task.id,
        &run.run_id,
        &[owed(2, HOST)],
    )
    .unwrap();
    task
}

fn attempt_completion(
    workspace: &Workspace,
    task: &Task,
    boundary: CompletionBoundary,
) -> Result<(), OrbitError> {
    let runtime = &workspace.runtime;
    match boundary {
        CompletionBoundary::AgentTool => orbit_core::adapter::tool_execution::run_tool(
            runtime,
            "orbit.task.update",
            json!({
                "id": task.id, "status": "done", "model": "gpt-6.1-sol",
                "execution_summary": "Candidate delivered and reviewed.",
                // Agent prose cannot replace the operator's measurement.
                "comment": "post-deploy: met 2\nAn agent claims the target was met.",
            }),
        )
        .map(|_| ()),
        CompletionBoundary::Approval => {
            task::approve_task(runtime, &task.id, None, None).map(|_| ())
        }
        CompletionBoundary::Desktop => {
            let mut session = ToolSessionContext::default();
            session
                .effective_capabilities
                .insert(McpCapability::Operator);
            let revision = task::desktop_task_snapshot(runtime, &task.id, &session)?.revision;
            task::desktop_task_write(
                runtime,
                DesktopTaskRequest {
                    request_id: format!("complete-{revision}"),
                    operation: DesktopTaskOperation::Review {
                        id: task.id.clone(),
                        expected_revision: revision,
                        verdict: DesktopReviewVerdict {
                            decision: DesktopReviewDecision::Accept,
                            rationale: "Candidate reviewed.".into(),
                            criteria: task
                                .acceptance_criteria
                                .iter()
                                .map(|criterion| DesktopCriterionOutcome {
                                    criterion: criterion.clone(),
                                    met: true,
                                    evidence: vec!["execution_summary".into()],
                                })
                                .collect(),
                            evidence: vec!["execution_summary".into()],
                            expected_run_id: task.job_run_id.clone(),
                            expected_head: None,
                            security_review: false,
                        },
                        complete: true,
                    },
                },
                None,
                None,
                &session,
            )
            .map(|_| ())
        }
        CompletionBoundary::Activity => RunLifecycle::update_task_from_activity(
            &orbit_core::test_support::EngineHost::new(runtime),
            &task.id,
            TaskActivityUpdate {
                status: TaskStatus::Done,
                expected_status: TaskStatus::Review,
                execution_summary: Some("Candidate delivered.".into()),
                comment: None,
                note: None,
                status_decision: None,
                agent: None,
                model: None,
                calling_run_id: None,
            },
        )
        .map(|_| ()),
        CompletionBoundary::Automation => RunLifecycle::apply_task_automation_update(
            &orbit_core::test_support::EngineHost::new(runtime),
            &task.id,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Done),
                ..Default::default()
            },
        )
        .map(|_| ()),
        CompletionBoundary::FinalRecovery => {
            let current = task::get_task(runtime.stored(), &task.id)?;
            let request = FinalRecoveryRequest {
                task_id: task.id.clone(),
                run_id: task.job_run_id.clone().unwrap(),
                observed: task::final_recovery_revision(runtime.stored(), &current)?,
                repo_root: workspace.repo.clone(),
                base_ref: "main".into(),
                completion: FinalRecoveryCompletion::Done,
                requeue_bound: Default::default(),
            };
            let decision = json!({
                "decision": "complete_no_diff",
                "evidence_commit": workspace.git(&["rev-parse", "HEAD"]),
                "rationale": "Delivered on base.",
            });
            let outcome = task::apply_final_recovery(runtime, &request, Some(&decision))?;
            assert!(
                matches!(
                    outcome,
                    FinalRecoveryOutcome::Completed {
                        status: TaskStatus::Done,
                        ..
                    }
                ),
                "{outcome:?}"
            );
            Ok(())
        }
    }
}

fn completion_requires_operator_measurement(boundary: CompletionBoundary) {
    let workspace = Workspace::new();
    let task = stopped_delivery_owing_measurement(&workspace);
    for state in ["owed", "failed"] {
        if state == "failed" {
            record(&workspace, &task, "post-deploy: failed 2\np95 was 180 ms.").unwrap();
        }
        let history = task::get_task_history(workspace.runtime.stored(), &task.id).unwrap();
        let comments = task::get_task_comments(workspace.runtime.stored(), &task.id).unwrap();
        let error = attempt_completion(&workspace, &task, boundary)
            .expect_err("completion must preserve owed or failed criteria");
        assert!(
            matches!(error, OrbitError::PolicyDenied(_)),
            "{boundary:?}: {error}"
        );
        let shown = show(&workspace, &task);
        assert_eq!(shown["status"], "review", "{boundary:?}");
        assert_eq!(shown["owed_criteria"][0]["state"], state);
        assert_eq!(
            task::get_task_history(workspace.runtime.stored(), &task.id).unwrap(),
            history
        );
        assert_eq!(
            task::get_task_comments(workspace.runtime.stored(), &task.id).unwrap(),
            comments
        );
    }
    record(
        &workspace,
        &task,
        "post-deploy: met 2\np95 was 121 ms after repair.",
    )
    .unwrap();
    crate::external_merge_fixture::land_commit_naming(&workspace.runtime, &task.id);
    attempt_completion(&workspace, &task, boundary).unwrap();
    assert_eq!(show(&workspace, &task)["status"], "done", "{boundary:?}");
    assert_eq!(show(&workspace, &task)["owed_criteria"][0]["state"], "met");
}

fn agent_done_requires_operator_measurement() {
    completion_requires_operator_measurement(CompletionBoundary::AgentTool);
}

fn approval_requires_operator_measurement() {
    completion_requires_operator_measurement(CompletionBoundary::Approval);
}

fn desktop_completion_requires_operator_measurement() {
    completion_requires_operator_measurement(CompletionBoundary::Desktop);
}

fn activity_completion_requires_operator_measurement() {
    completion_requires_operator_measurement(CompletionBoundary::Activity);
}

fn automation_completion_requires_operator_measurement() {
    completion_requires_operator_measurement(CompletionBoundary::Automation);
}

fn final_recovery_completion_requires_operator_measurement() {
    completion_requires_operator_measurement(CompletionBoundary::FinalRecovery);
}

fn human_force_completion_is_audited_without_fabricating_a_measurement() {
    let workspace = Workspace::new();
    let task = stopped_delivery_owing_measurement(&workspace);
    assert!(
        orbit_core::adapter::tool_execution::run_tool(
            &workspace.runtime,
            "orbit.task.update",
            json!({
                "id": task.id, "status": "done", "model": "gpt-6.1-sol", "force": true,
            })
        )
        .is_err(),
        "agents cannot request the human force override"
    );
    assert!(
        task::force_update_task_with_identity(
            &workspace.runtime,
            &task.id,
            TaskUpdateParams {
                status: Some(TaskStatus::Done),
                ..Default::default()
            },
            Some("codex".into()),
            Some("gpt-6.1-sol".into())
        )
        .is_err(),
        "an agent identity cannot bypass the measurement precondition"
    );
    task::force_update_task_with_identity(
        &workspace.runtime,
        &task.id,
        TaskUpdateParams {
            status: Some(TaskStatus::Done),
            lands_nothing: Some("Fixture close".into()),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    assert_eq!(show(&workspace, &task)["status"], "done");
    assert_eq!(show(&workspace, &task)["owed_criteria"][0]["state"], "owed");
    let history = task::get_task_history(workspace.runtime.stored(), &task.id).unwrap();
    assert!(history.iter().any(|entry| entry.event == "forced"
        && entry.from_status == Some(TaskStatus::Review)
        && entry.to_status == Some(TaskStatus::Done)));

    // Recovery must record the terminal refusal even though the forced task
    // still owes the measurement. It must not attempt completion again.
    let current = task::get_task(workspace.runtime.stored(), &task.id).unwrap();
    let request = FinalRecoveryRequest {
        task_id: task.id.clone(),
        run_id: "jrun-terminal-owed-recovery".into(),
        observed: task::final_recovery_revision(workspace.runtime.stored(), &current).unwrap(),
        repo_root: workspace.repo.clone(),
        base_ref: "main".into(),
        completion: FinalRecoveryCompletion::Done,
        requeue_bound: Default::default(),
    };
    let decision = json!({
        "decision": "complete_no_diff",
        "evidence_commit": workspace.git(&["rev-parse", "HEAD"]),
        "rationale": "Delivered on base.",
    });
    let outcome =
        task::apply_final_recovery(&workspace.runtime, &request, Some(&decision)).unwrap();
    assert!(
        matches!(outcome, FinalRecoveryOutcome::Refused { ref reason } if reason.contains("already done")),
        "{outcome:?}"
    );
    assert_eq!(show(&workspace, &task)["status"], "done");
    assert_eq!(show(&workspace, &task)["owed_criteria"][0]["state"], "owed");
    let comments = task::get_task_comments(workspace.runtime.stored(), &task.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|comment| comment.message.contains(&request.run_id)
                && comment.message.contains("outcome=refused")
                && comment.message.contains("already done"))
    );
    let history = task::get_task_history(workspace.runtime.stored(), &task.id).unwrap();
    assert!(history.iter().any(|entry| matches!(&entry.decision,
        Some(orbit_types::task::TaskDecision::FinalRecovery { run_id, .. }) if run_id == &request.run_id)));
    assert_eq!(
        task::apply_final_recovery(&workspace.runtime, &request, Some(&decision)).unwrap(),
        outcome
    );
}

crate::scenario_table!(
    completion_requires_operator_measurement_scenarios,
    agent_done_requires_operator_measurement,
    approval_requires_operator_measurement,
    desktop_completion_requires_operator_measurement,
    activity_completion_requires_operator_measurement,
    automation_completion_requires_operator_measurement,
    final_recovery_completion_requires_operator_measurement,
    human_force_completion_is_audited_without_fabricating_a_measurement
);

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    a_post_deploy_finding_is_recorded_without_holding_admission_scenarios,
    a_post_deploy_finding_is_recorded_without_holding_admission,
    a_typed_post_deploy_manual_qa_criterion_adds_no_multi_host_warning,
    a_mixed_multi_host_warning_keeps_holding_for_its_pre_delivery_criterion,
    a_mixed_multi_host_warning_with_oxford_comma_keeps_holding_for_its_pre_delivery_criterion,
    an_owed_post_deploy_criterion_settles_in_review_until_an_operator_records_it,
    a_reused_candidate_keeps_its_previous_runs_post_deploy_obligation,
    post_deploy_operator_measurements_do_not_hold_candidate_admission,
    unreadable_newest_post_deploy_history_refuses_completion_and_show,
    legacy_note_only_post_deploy_history_matches_typed_completion_and_show
);
