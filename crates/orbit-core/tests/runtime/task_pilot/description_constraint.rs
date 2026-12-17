//! Public task-pilot boundary for a description-level constraint that
//! contradicts the pinned implementation.
//!
//! One fixture carries both sides of the acceptance check, modelled on the
//! ORB-28455 pattern: a behavior-preserving description that separately
//! requires a store-free read while the pinned `effective config show`
//! command reads persisted review-switch state must hold through the
//! existing holding warning (no fabricated criterion index); the same brief
//! expressly permitting that stored read, or stating the new read is the
//! work, must not hold. The incident is a behavior-preserving task admitted
//! with both constraints in its description while the pilot only checked
//! numbered criteria [ORB-37846].

use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_types::task::{Task, TaskStatus};
use serde_json::{Value, json};

use super::Workspace;

fn description_level_store_free_conflict_holds_until_permitted_or_intended() {
    let workspace = Workspace::new();
    workspace.commit_file(
        "src/config_state.rs",
        "pub fn effective_config_show() -> &'static str { persisted_review_switches() }\n",
        "pin the state-reading command",
    );

    let conflicting = filed(
        &workspace,
        "Scoped config reads must need only Base in their read flow and use no store. \
         This task changes no behaviour.",
    );
    let conflicting_audit = assess(
        &workspace,
        &conflicting,
        json!([{
            "text": "Description requires scoped config reads to need only Base with no store \
                     and states the change keeps behavior unchanged, while the pinned \
                     `effective config show` reads persisted review-switch state \
                     (src/config_state.rs:1 shows the persisted review-switch read). \
                     Resolve the description before admission.",
            "holds_promotion": true
        }]),
    );
    assert_holds(
        &conflicting_audit,
        "only base",
        "ORB-37846: an explicit store-free description against a state-reading \
         command must hold promotion",
    );
    assert_public_hold(&workspace, &conflicting, "only base");

    let permitted = filed(
        &workspace,
        "Scoped config reads use no store except that `effective config show` may open \
         stored state on demand for the existing review-switch state. \
         This task changes no behaviour.",
    );
    let permitted_audit = assess(&workspace, &permitted, json!([]));
    assert_no_description_hold(
        &permitted_audit,
        "an expressly permitted on-demand stored read must not hold promotion",
    );
    assert_public_clear(&workspace, &permitted);

    let intended = filed(
        &workspace,
        "Change `effective config show` to read persisted review-switch state through \
         Stored. The new stored read is the work of this task.",
    );
    let intended_audit = assess(&workspace, &intended, json!([]));
    assert_no_description_hold(
        &intended_audit,
        "a description that states the new read is the work must not hold promotion",
    );
    assert_public_clear(&workspace, &intended);
}

fn filed(workspace: &Workspace, description: &str) -> Task {
    task::add_task(
        &workspace.runtime,
        TaskAddParams {
            title: "Description-constraint fixture".into(),
            description: description.into(),
            acceptance_criteria: vec!["The scoped config read path is covered.".into()],
            plan: "Inspect README.md.".into(),
            status: Some(TaskStatus::Proposed),
            context_files: vec!["file:README.md".into()],
            ..Default::default()
        },
    )
    .unwrap()
}

fn assess(workspace: &Workspace, task: &Task, utility_warnings: Value) -> Value {
    let prepared = workspace.prepare(&[&task.id]);
    let current = task::get_task(workspace.runtime.stored(), &task.id).unwrap();
    assert_eq!(current.status, TaskStatus::Proposed);
    let assessment = json!({
        "task_id": task.id,
        "context_files_before": current.context_files,
        "context_files_after": ["file:README.md"],
        "disposition": "selectors",
        "recommended_crew": "fixture",
        "recommended_complexity": "low",
        "confidence": "high",
        "assessment_rationale": "README.md contains the affected material.",
        "validation_approach": "Exercise the description-constraint hold boundary.",
        "evidence_gaps": [],
        "reassessment_triggers": [],
        "blocked_by": [],
        "adr_conflicts": [],
        "utility_warnings": utility_warnings,
        "surface_warnings": [],
        "duplicate_of": null,
        "already_landed": null,
    });
    let applied = workspace.action(
        "apply_task_pilot_results",
        json!({
            "workspace_path": workspace.repo,
            "prepared": prepared,
            "results": [{
                "partition_index": 0,
                "task_ids": [task.id],
                "tasks": [assessment],
            }],
        }),
    );
    assert_eq!(applied["status"], "succeeded", "{applied}");
    assert_eq!(applied["applied_count"], 1, "{applied}");
    assert_eq!(
        task::get_task(workspace.runtime.stored(), &task.id)
            .unwrap()
            .status,
        TaskStatus::Proposed,
        "apply records the outcome and leaves the task proposed"
    );
    let comments = task::get_task_comments(workspace.runtime.stored(), &task.id).unwrap();
    super::pilot_audit(&workspace.runtime, &task.id, comments.last().unwrap())
}

fn assert_holds(audit: &Value, constraint: &str, message: &str) {
    let warnings = audit["assessment"]["utility_warnings"]
        .as_array()
        .unwrap_or_else(|| panic!("{message}: {audit}"));
    let finding = warnings
        .iter()
        .find(|finding| {
            finding["text"]
                .as_str()
                .is_some_and(|text| text.to_ascii_lowercase().contains(constraint))
        })
        .unwrap_or_else(|| panic!("{message}: no finding names {constraint}: {audit}"));
    assert_eq!(finding["holds_promotion"], true, "{message}: {finding}");
    assert!(
        audit["assessment"]["contract_conflicts"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .is_empty(),
        "{message}: a description-level hold must not fabricate a criterion index: {audit}",
    );
}

fn assert_no_description_hold(audit: &Value, message: &str) {
    let warnings = audit["assessment"]["utility_warnings"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        warnings.iter().all(|finding| {
            finding.get("holds_promotion").and_then(Value::as_bool) != Some(true)
        }),
        "{message}: {warnings:?}"
    );
    assert!(
        audit["assessment"]["contract_conflicts"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .is_empty(),
        "{message}: no criterion index is fabricated: {audit}"
    );
}

fn assert_public_hold(workspace: &Workspace, task: &Task, constraint: &str) {
    let findings = public_warnings(workspace, task);
    assert!(
        findings.iter().any(|finding| {
            finding.kind == "utility_warnings"
                && finding.text.to_ascii_lowercase().contains(constraint)
        }),
        "task_pilot_warnings must name {constraint} for a proposed task: {findings:?}"
    );
}

fn assert_public_clear(workspace: &Workspace, task: &Task) {
    let findings = public_warnings(workspace, task);
    assert!(
        findings.is_empty(),
        "task_pilot_warnings must be empty when the stored read is permitted or intended: {findings:?}"
    );
}

fn public_warnings(
    workspace: &Workspace,
    task: &Task,
) -> Vec<orbit_types::workflow::DrainHoldFinding> {
    let comments = task::get_task_comments(workspace.runtime.stored(), &task.id).unwrap();
    orbit_core::app::task::task_pilot_warning_findings(
        workspace.runtime.stored(),
        task,
        &comments,
        &|_| false,
    )
}

crate::scenario_table!(
    description_constraint_scenarios,
    description_level_store_free_conflict_holds_until_permitted_or_intended,
);
