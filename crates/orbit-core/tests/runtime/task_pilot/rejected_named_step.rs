//! Public task-pilot boundary for a named task the outcome relies on.
//!
//! One fixture carries both sides of the acceptance check. A criterion or
//! description that treats another task as a required step holds when that
//! task was rejected or archived, and the entry cites the task and its
//! rejection note. The same wording against an open or done task adds no
//! `contract_conflicts` entry. The incident is a criterion that said a
//! rejected task alone enforces the outcome [ORB-29690].

use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_types::task::{Task, TaskStatus};
use serde_json::{Value, json};

use super::Workspace;

fn rejected_named_step_holds_and_done_named_step_does_not() {
    let workspace = Workspace::new();
    let rejected = predecessor(&workspace, TaskStatus::Proposed, "Rejected step");
    let rejection_note = "the design must record that the refusal was dropped";
    task::reject_task(
        workspace.runtime.host(),
        &rejected.id,
        rejection_note.to_string(),
        None,
    )
    .expect("reject the named step");
    let open = predecessor(&workspace, TaskStatus::Backlog, "Open step");
    let done = predecessor(&workspace, TaskStatus::Done, "Done step");
    let archived = predecessor(&workspace, TaskStatus::Proposed, "Archived step");
    task::archive_task_as_operator(workspace.runtime.run(), &archived.id, false)
        .expect("archive the named step");

    let held = consumer(
        &workspace,
        "Record the named-step hold.",
        &format!("{} alone enforces the refusal.", rejected.id),
    );
    let held_audit = assess(&workspace, &held);
    assert_conflict(
        &held_audit,
        &rejected.id,
        rejection_note,
        "ORB-29690: a rejected task a criterion says alone enforces must hold",
    );
    assert_public_conflict(&workspace, &held, &rejected.id, rejection_note);

    let described = consumer(
        &workspace,
        &format!("The outcome depends on {}.", archived.id),
        "The fixture records the description hold.",
    );
    let described_audit = assess(&workspace, &described);
    assert_conflict(
        &described_audit,
        &archived.id,
        "(none recorded)",
        "an archived task the description depends on must hold",
    );
    assert_public_conflict(&workspace, &described, &archived.id, "(none recorded)");

    let done_named = consumer(
        &workspace,
        "Record that a done step does not hold.",
        &format!("{} alone enforces the refusal.", done.id),
    );
    assert_no_conflict(
        &assess(&workspace, &done_named),
        "a done task the criterion relies on must raise no entry",
    );
    assert_public_clear(&workspace, &done_named);

    let open_named = consumer(
        &workspace,
        "Record that an open step does not hold.",
        &format!("{} alone enforces the refusal.", open.id),
    );
    assert_no_conflict(
        &assess(&workspace, &open_named),
        "an open task the criterion relies on must raise no entry",
    );
    assert_public_clear(&workspace, &open_named);

    let cited = consumer(
        &workspace,
        &format!(
            "Earlier criteria said {} \"alone enforces the refusal\".",
            rejected.id
        ),
        "The fixture records a citation, not a step.",
    );
    assert_no_conflict(
        &assess(&workspace, &cited),
        "a citation of a rejected task must raise no entry",
    );
    assert_public_clear(&workspace, &cited);

    let mentioned = consumer(
        &workspace,
        "Background only.",
        &format!("See {} for the history of this check.", rejected.id),
    );
    assert_no_conflict(
        &assess(&workspace, &mentioned),
        "naming a rejected task without relying on it must raise no entry",
    );
    assert_public_clear(&workspace, &mentioned);
}

fn predecessor(workspace: &Workspace, status: TaskStatus, title: &str) -> Task {
    task::add_task(
        workspace.runtime.run(),
        TaskAddParams {
            title: title.into(),
            description: format!("{title} is a named step."),
            acceptance_criteria: vec!["The named step is recorded.".into()],
            plan: "Inspect README.md.".into(),
            status: Some(status),
            ..Default::default()
        },
    )
    .unwrap_or_else(|error| panic!("file {title}: {error}"))
}

fn consumer(workspace: &Workspace, description: &str, criterion: &str) -> Task {
    task::add_task(
        workspace.runtime.run(),
        TaskAddParams {
            title: "Named step consumer".into(),
            description: description.into(),
            acceptance_criteria: vec![criterion.into()],
            plan: "Inspect README.md.".into(),
            status: Some(TaskStatus::Proposed),
            context_files: vec!["file:README.md".into()],
            ..Default::default()
        },
    )
    .expect("file the consumer")
}

fn assess(workspace: &Workspace, task: &Task) -> Value {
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
        "validation_approach": "Exercise the rejected named-step hold.",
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
        "apply records the hold and leaves the task proposed"
    );
    let comments = task::get_task_comments(workspace.runtime.stored(), &task.id).unwrap();
    super::pilot_audit(&workspace.runtime, &task.id, comments.last().unwrap())
}

fn assert_conflict(audit: &Value, id: &str, note: &str, message: &str) {
    let entries = audit["assessment"]["contract_conflicts"]
        .as_array()
        .unwrap_or_else(|| panic!("{message}: {audit}"));
    let entry = entries
        .iter()
        .find(|entry| {
            entry["evidence"]
                .as_str()
                .is_some_and(|evidence| evidence.contains(id) && evidence.contains(note))
        })
        .unwrap_or_else(|| panic!("{message}: no entry cites {id} and {note}: {audit}"));
    assert!(
        entry.get("holds_promotion").is_none(),
        "{message}: contract_conflicts has no holds_promotion opt-out: {entry}"
    );
    assert!(
        entry["criterion"]
            .as_u64()
            .is_some_and(|criterion| criterion >= 1),
        "{message}: {entry}"
    );
}

fn assert_no_conflict(audit: &Value, message: &str) {
    let entries = audit["assessment"]["contract_conflicts"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(entries.is_empty(), "{message}: {entries:?} in {audit}");
}

fn assert_public_conflict(workspace: &Workspace, task: &Task, id: &str, note: &str) {
    let findings = public_warnings(workspace, task);
    assert!(
        findings.iter().any(|finding| {
            finding.kind == "contract_conflicts"
                && finding.text.contains(id)
                && finding.text.contains(note)
        }),
        "task_pilot_warnings must cite {id} and {note}: {findings:?}"
    );
}

fn assert_public_clear(workspace: &Workspace, task: &Task) {
    let findings = public_warnings(workspace, task);
    assert!(
        findings.is_empty(),
        "task_pilot_warnings must be empty when the named task is not a rejected step: {findings:?}"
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
    rejected_named_step_scenarios,
    rejected_named_step_holds_and_done_named_step_does_not,
);
