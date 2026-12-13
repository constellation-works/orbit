//! Owner audit/cursor requirements are machine findings, not tool-name grants.

use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_engine::Dispatch;
use orbit_types::task::TaskStatus;

use super::*;

const CRITERION: &str = "Scan the authoritative workspace tool audit strictly after the completed predecessor's cursor; preserve that cursor if its evidence cannot be read.";

const CURSOR_PATH: &str = "tool-failure-cursor.json";

const CURSOR: &[u8] = br#"{"schema_version":1,"cursor":"2026-10-20T07:40:00Z","events_scanned":7}"#;

fn finding() -> Value {
    json!({"required_machine": [{
        "criterion": 1, "machine": OWNER,
        "evidence": "The authoritative owner audit and completed predecessor cursor cannot be substituted with the follower audit or read through the task-scoped bridge.",
    }]})
}

fn scan() -> (Pair, String) {
    let mut pair = Pair::new(0);
    let predecessor = task::add_task(
        pair.wire.owner.run(),
        TaskAddParams {
            title: "Completed audit scan".into(),
            description: "Historical cursor fixture.".into(),
            status: Some(TaskStatus::Review),
            ..Default::default()
        },
    )
    .unwrap();
    task::update_task_as_human(
        pair.wire.owner.run(),
        &predecessor.id,
        TaskUpdateParams {
            status: Some(TaskStatus::Done),
            execution_summary: Some("Cursor: 2026-10-20T07:40:00Z".into()),
            upsert_artifacts: vec![TaskArtifact {
                path: CURSOR_PATH.into(),
                content: CURSOR.to_vec(),
                media_type: "application/json".into(),
                created_by: None,
            }],
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .unwrap();
    let id = backlog_task_with_input(
        &pair.wire.owner,
        &pair.owner_repo,
        "src/f0.rs",
        None,
        json!({
            "title": "Scan workspace failures",
            "description": format!("Read the authoritative workspace audit and completed predecessor {}'s cursor artifact, falling back to its summary only. Never substitute another audit or guess the window.", predecessor.id),
            "acceptance_criteria": [CRITERION],
            "required_tools": ["orbit.task.artifact:get", "orbit.task.list", "orbit.task.show"],
        }),
    );
    pair.tasks.push(id);
    (pair, predecessor.id)
}

fn assert_cursor(pair: &Pair, predecessor: &str) {
    let artifact = task::get_task_artifact(pair.wire.owner.stored(), predecessor, CURSOR_PATH)
        .unwrap()
        .unwrap();
    assert_eq!(
        artifact.content, CURSOR,
        "admission never advances the predecessor cursor"
    );
    assert_eq!(pair.owner_status(predecessor), "done");
}

fn assert_owner_eligible(pair: &Pair, predecessor: &str) {
    let selected = action(pair, "list_backlog_tasks", json!({}));
    assert!(
        selected["task_ids"]
            .as_array()
            .unwrap()
            .contains(&json!(pair.tasks[0])),
        "{selected}"
    );
    let summary = orbit_core::adapter::tool_execution::run_tool(
        pair.wire.owner.run(),
        "orbit.task.show",
        json!({"id": predecessor, "field": "execution_summary"}),
    )
    .unwrap();
    assert_eq!(
        summary, "Cursor: 2026-10-20T07:40:00Z",
        "the owner retains authorized predecessor reads"
    );
    assert_cursor(pair, predecessor);
}

fn assert_follower_held(pair: &Pair, drain: &str, pass: &Value) {
    assert!(error_of(pass).is_empty(), "{pass}");
    assert_eq!(pass["admitted"], 0, "{pass}");
    assert!(pair.owner_claims().is_empty(), "no follower claim");
    assert!(pair.leaf_runs().is_empty(), "no leaf can set up a worktree");
    assert_eq!(pair.owner_status(&pair.tasks[0]), "backlog");
    let (reason, detail) = recorded_wait(pair, drain, &pair.tasks[0]);
    assert_eq!(reason, "owner_hold", "{detail}");
    assert!(
        detail.starts_with("Machine requirement: criterion 1"),
        "{detail}"
    );
    assert_eq!(
        pair.owner_task(&pair.tasks[0])["required_tools"],
        json!([
            "orbit.task.artifact:get",
            "orbit.task.list",
            "orbit.task.show"
        ])
    );
}

fn owner_evidence_requires_a_typed_finding_despite_supported_tool_names() {
    // Reproduce the missing finding: tool names alone admit this contract
    // (F2026-10-531). The broker boundary suite separately proves that its
    // scoped reads refuse a predecessor; an in-process owner route is broader.
    let (gap, predecessor) = scan();
    apply_assessment(&gap, CRITERION, json!({}));
    let drain = gap.start_drain();
    let leaf = gap.queued_leaf(&drain, 1);
    assert_eq!(gap.claimed_task(&leaf), gap.tasks[0]);
    assert_cursor(&gap, &predecessor);

    let (pair, predecessor) = scan();
    let prepared = prepare(&pair, &pair.tasks[0]);
    assert_eq!(prepared["owner_machine"]["machine_id"], OWNER);
    apply_assessment(&pair, CRITERION, finding());
    assert_owner_eligible(&pair, &predecessor);
    let drain = pair.start_drain();
    let pass = pair.pass(&drain);
    assert_follower_held(&pair, &drain, &pass);
    assert_cursor(&pair, &predecessor);

    // The same bridged names remain portable when all required reads fit
    // their scopes. No scan-title special case or tool mutation is involved.
    let portable = backlog_task_with_input(
        &pair.wire.owner,
        &pair.owner_repo,
        "src/portable.rs",
        None,
        json!({
            "title": "Scan workspace failures",
            "acceptance_criteria": ["List owner tasks and read only this task's artifacts."],
            "required_tools": ["orbit.task.artifact:get", "orbit.task.list", "orbit.task.show"],
        }),
    );
    let leaf = pair.queued_leaf(&drain, 1);
    assert_eq!(pair.claimed_task(&leaf), portable);
    assert!(!pair.owner_has_claim_for_task(&pair.tasks[0]));
    assert_cursor(&pair, &predecessor);
}

fn owner_evidence_applied_after_selection_is_rechecked_before_claim() {
    let (pair, predecessor) = scan();
    let input = assessment_input(&pair, CRITERION, finding());
    let owner = pair.wire.owner.clone();
    let drain = pair.start_drain();
    let pass = orbit_core::test_support::with_pull_admission_checkpoint(
        move || {
            let output = orbit_core::test_support::EngineHost::new(owner.run())
                .run_deterministic(
                    "apply_task_pilot_results",
                    &json!({}),
                    &input,
                    ToolContext::default(),
                )
                .unwrap();
            assert_eq!(output["applied_count"], 1, "{output}");
        },
        || pair.pass(&drain),
    );
    assert_follower_held(&pair, &drain, &pass);
    assert_owner_eligible(&pair, &predecessor);
}

fn an_owner_scan_still_requires_an_independent_operator_handoff() {
    let (pair, predecessor) = scan();
    let mut findings = finding();
    findings["disposition"] = json!("host_operational");
    findings["context_files_after"] = json!([]);
    findings["evidence"] = json!(
        "The operator must re-home and re-author this report's evidence contract before execution."
    );
    apply_assessment(&pair, CRITERION, findings);
    let selected = action(&pair, "list_backlog_tasks", json!({}));
    assert!(
        !selected["task_ids"]
            .as_array()
            .unwrap()
            .contains(&json!(pair.tasks[0])),
        "owner routing does not release the handoff: {selected}"
    );
    let drain = pair.start_drain();
    let pass = pair.pass(&drain);
    assert!(error_of(&pass).is_empty(), "{pass}");
    assert!(pair.owner_claims().is_empty());
    assert!(pair.leaf_runs().is_empty());
    let (_, detail) = recorded_wait(&pair, &drain, &pair.tasks[0]);
    assert!(detail.contains("host_operational"), "{detail}");
    assert_cursor(&pair, &predecessor);
}

fn explicit_owner_host_criterion_cannot_admit_follower_with_empty_required_machine() {
    // A deployed release named as the comparison baseline, with or without a
    // comparison keyword before `deployed`, both hold the follower.
    owner_criterion_cannot_admit_follower_with_empty_required_machine(
        "Run the candidate timing protocol on the workspace owner host \
        against the deployed release as the baseline.",
    );
    owner_criterion_cannot_admit_follower_with_empty_required_machine(
        "Run the candidate timing protocol on the workspace owner host \
        with the deployed release as the baseline.",
    );
}

fn owner_criterion_cannot_admit_follower_with_empty_required_machine(owner_criterion: &str) {
    let mut pair = Pair::new(0);
    let owner_task = backlog_task_with_input(
        &pair.wire.owner,
        &pair.owner_repo,
        "src/f0.rs",
        None,
        json!({
            "title": "Run paired timing on owner",
            "acceptance_criteria": [
                "A store test counts bundle reads for one stale row.",
                owner_criterion,
            ],
        }),
    );
    pair.tasks.push(owner_task.clone());

    // Applying an assessment with empty `required_machine` is refused at apply.
    let prepared = prepare(&pair, &owner_task);
    let refused = action(
        &pair,
        "apply_task_pilot_results",
        json!({
            "workspace_path": pair.owner_repo,
            "prepared": prepared,
            "results": [{
                "partition_index": 0,
                "task_ids": [owner_task],
                "tasks": [{
                    "task_id": owner_task,
                    "context_files_before": ["file:src/f0.rs"],
                    "context_files_after": ["file:src/f0.rs"],
                    "disposition": "selectors",
                    "recommended_crew": "fixture",
                    "recommended_complexity": "low",
                    "confidence": "high",
                    "assessment_rationale": "The file contains the repair.",
                    "validation_approach": "Run paired timing on the ws_orbit owner host.",
                    "evidence_gaps": [],
                    "reassessment_triggers": [],
                    "blocked_by": [],
                    "adr_conflicts": [],
                    "utility_warnings": [],
                    "surface_warnings": [],
                    "duplicate_of": null,
                    "already_landed": null,
                    "required_machine": [],
                    "post_deploy": [],
                }],
            }],
        }),
    );
    assert_eq!(refused["applied_count"], 0, "{refused}");
    assert_eq!(refused["repair_count"], 1, "{refused}");
    assert_eq!(
        refused["task_outcomes"][0]["outcome"], "invalid",
        "{refused}"
    );
    let error = refused["task_outcomes"][0]["error"]
        .as_str()
        .unwrap_or_default();
    assert!(
        error.contains("required_machine") && error.contains("criterion 2"),
        "{refused}"
    );

    // Even while unrecorded on a backlog task, a non-owner follower cannot claim it.
    let drain = pair.start_drain();
    let pass = pair.pass(&drain);
    assert!(error_of(&pass).is_empty(), "{pass}");
    assert_eq!(pass["admitted"], 0, "{pass}");
    assert!(pair.owner_claims().is_empty(), "no follower claim");
    assert!(pair.leaf_runs().is_empty(), "no leaf run");
    let (reason, detail) = recorded_wait(&pair, &drain, &owner_task);
    assert_eq!(reason, "owner_hold", "{detail}");
    assert!(
        detail.starts_with("Owner-host requirement: criterion 2"),
        "{detail}"
    );

    // Recording the evidenced `required_machine` entry keeps followers held via
    // `Machine requirement` while allowing the owner to take the leaf.
    let prepared = prepare(&pair, &owner_task);
    let recorded = action(
        &pair,
        "apply_task_pilot_results",
        json!({
            "workspace_path": pair.owner_repo,
            "prepared": prepared,
            "results": [{
                "partition_index": 0,
                "task_ids": [owner_task],
                "tasks": [{
                    "task_id": owner_task,
                    "context_files_before": ["file:src/f0.rs"],
                    "context_files_after": ["file:src/f0.rs"],
                    "disposition": "selectors",
                    "recommended_crew": "fixture",
                    "recommended_complexity": "low",
                    "confidence": "high",
                    "assessment_rationale": "The file contains the repair.",
                    "validation_approach": "Run paired timing on the ws_orbit owner host.",
                    "evidence_gaps": [],
                    "reassessment_triggers": [],
                    "blocked_by": [],
                    "adr_conflicts": [],
                    "utility_warnings": [],
                    "surface_warnings": [],
                    "duplicate_of": null,
                    "already_landed": null,
                    "required_machine": [{
                        "criterion": 2,
                        "machine": OWNER,
                        "evidence": "Criterion 2 runs the paired timing protocol on the \
                            ws_orbit owner host.",
                    }],
                    "post_deploy": [],
                }],
            }],
        }),
    );
    assert_eq!(recorded["applied_count"], 1, "{recorded}");
    let pass = pair.pass(&drain);
    assert_eq!(pass["admitted"], 0, "{pass}");
    let (reason, detail) = recorded_wait(&pair, &drain, &owner_task);
    assert_eq!(reason, "owner_hold", "{detail}");
    assert!(
        detail.starts_with("Machine requirement: criterion 2"),
        "{detail}"
    );
    let owner_eligible = action(&pair, "list_backlog_tasks", json!({}));
    assert!(
        owner_eligible["task_ids"]
            .as_array()
            .unwrap()
            .contains(&json!(owner_task)),
        "owner must carry out the leaf once required_machine is recorded: {owner_eligible}"
    );

    // A portable bridge-read criterion and a typed `post_deploy` criterion remain
    // claimable by the follower.
    let portable = backlog_task_with_input(
        &pair.wire.owner,
        &pair.owner_repo,
        "src/f1.rs",
        None,
        json!({
            "title": "Read owner task via bridge",
            "acceptance_criteria": [concat!(
                "Read this task from the workspace owner via `orbit.task.show` ",
                "through the claimed-workspace bridge."
            )],
        }),
    );
    let leaf = pair.queued_leaf(&drain, 1);
    assert_eq!(pair.claimed_task(&leaf), portable);

    let mut post_deploy_pair = Pair::new(0);
    let post_deploy_task = backlog_task_with_input(
        &post_deploy_pair.wire.owner,
        &post_deploy_pair.owner_repo,
        "src/f0.rs",
        None,
        json!({
            "title": "Measure deployed owner latency",
            "acceptance_criteria": [concat!(
                "After deployment to the workspace owner host, ",
                "measure live readiness p95 latency."
            )],
        }),
    );
    post_deploy_pair.tasks.push(post_deploy_task.clone());
    let prepared = prepare(&post_deploy_pair, &post_deploy_task);
    let post_deploy_applied = action(
        &post_deploy_pair,
        "apply_task_pilot_results",
        json!({
            "workspace_path": post_deploy_pair.owner_repo,
            "prepared": prepared,
            "results": [{
                "partition_index": 0,
                "task_ids": [post_deploy_task],
                "tasks": [{
                    "task_id": post_deploy_task,
                    "context_files_before": ["file:src/f0.rs"],
                    "context_files_after": ["file:src/f0.rs"],
                    "disposition": "selectors",
                    "recommended_crew": "fixture",
                    "recommended_complexity": "low",
                    "confidence": "high",
                    "assessment_rationale": "The file contains the repair.",
                    "validation_approach": "Hand off post-deploy latency measurement.",
                    "evidence_gaps": [],
                    "reassessment_triggers": [],
                    "blocked_by": [],
                    "adr_conflicts": [],
                    "utility_warnings": [],
                    "surface_warnings": [],
                    "duplicate_of": null,
                    "already_landed": null,
                    "required_machine": [],
                    "post_deploy": [{
                        "criterion": 1,
                        "host": OWNER,
                        "command": "orbit-latency --samples 20 /api/readiness",
                        "evidence": "Only the deployed service on the owner serves live \
                            readiness.",
                    }],
                }],
            }],
        }),
    );
    assert_eq!(
        post_deploy_applied["applied_count"], 1,
        "{post_deploy_applied}"
    );
    let post_deploy_drain = post_deploy_pair.start_drain();
    let leaf = post_deploy_pair.queued_leaf(&post_deploy_drain, 1);
    assert_eq!(post_deploy_pair.claimed_task(&leaf), post_deploy_task);
}

fn a_test_of_owner_placement_can_be_claimed_by_a_follower() {
    let mut pair = Pair::new(0);
    let criterion =
        "A unit test verifies that task reconciliation runs on the workspace owner host.";
    let task = backlog_task_with_input(
        &pair.wire.owner,
        &pair.owner_repo,
        "src/f0.rs",
        None,
        json!({"title": "Test reconciliation placement", "acceptance_criteria": [criterion]}),
    );
    pair.tasks.push(task.clone());
    apply_assessment(&pair, criterion, json!({"required_machine": []}));
    let drain = pair.start_drain();
    let leaf = pair.queued_leaf(&drain, 1);
    assert_eq!(pair.claimed_task(&leaf), task);
}

crate::scenario_table!(
    owner_evidence_admission_scenarios,
    owner_evidence_requires_a_typed_finding_despite_supported_tool_names,
    owner_evidence_applied_after_selection_is_rechecked_before_claim,
    an_owner_scan_still_requires_an_independent_operator_handoff,
    explicit_owner_host_criterion_cannot_admit_follower_with_empty_required_machine,
    a_test_of_owner_placement_can_be_claimed_by_a_follower
);
