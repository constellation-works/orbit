//! Desktop review verdicts refuse evidence they cannot resolve. A refusal names
//! the rejected entry, or the criterion that cites it, and the forms a verdict
//! accepts, so a captain can correct the entry from the message alone.

use orbit_common::OrbitError;
use orbit_core::adapter::tool_execution;
use orbit_core::app::task;
use orbit_core::runtime::Run;
use orbit_engine::{RunLifecycle, TaskAutomationUpdate};
use orbit_types::desktop::{
    DesktopCriterionOutcome, DesktopReviewDecision, DesktopReviewVerdict, DesktopTaskOperation,
    DesktopTaskRequest,
};
use orbit_types::task::TaskStatus;
use orbit_types::tool::{McpCapability, ToolSessionContext};
use serde_json::json;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

const CRITERION: &str = "The review report is written.";

const RUN: &str = "jrun-fixture-review";

fn test_runtime() -> (TempDir, Run, PathBuf) {
    let root =
        TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).expect("create tempdir");
    let global_root = root.path().join("global");
    let repo_root = root.path().join("repo");
    let workspace_root = repo_root.join(".orbit");
    std::fs::create_dir_all(&global_root).expect("create global root");
    std::fs::create_dir_all(&workspace_root).expect("create workspace root");
    let runtime = orbit_core::composition::from_roots(&global_root, &workspace_root)
        .expect("build test runtime");
    (root, runtime, repo_root)
}

fn operator() -> ToolSessionContext {
    ToolSessionContext {
        effective_capabilities: BTreeSet::from([McpCapability::Operator]),
        ..ToolSessionContext::default()
    }
}

/// A task in review with a non-empty execution summary, the state a captain
/// reviews. Its single acceptance criterion is [`CRITERION`].
fn task_in_review(runtime: &Run, repo_root: &Path) -> String {
    let added = tool_execution::run_tool(
        runtime,
        "orbit.task.add",
        json!({
            "title": "Review the report",
            "description": "Fixture task for desktop review verdicts.",
            "acceptance_criteria": [CRITERION],
            "complexity": "low",
            "workspace": repo_root.to_string_lossy(),
            "type": "feature",
            "model": "codex"
        }),
    )
    .expect("add task");
    let id = added["id"].as_str().expect("task id").to_string();
    let steps = [
        json!({ "id": id, "plan": "1. Write the report.", "model": "codex" }),
        json!({ "id": id, "status": "backlog", "model": "codex" }),
        json!({ "id": id, "status": "in_progress", "model": "codex" }),
        json!({
            "id": id,
            "status": "review",
            "execution_summary": "Report written.",
            "model": "codex"
        }),
    ];
    for step in steps {
        tool_execution::run_tool(runtime, "orbit.task.update", step).expect("advance task");
    }
    id
}

fn owned(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_string()).collect()
}

/// A non-completing accept whose verdict cites `verdict_evidence` and whose
/// single criterion cites `criterion_evidence`.
fn review(
    id: &str,
    revision: &str,
    verdict_evidence: &[&str],
    criterion_evidence: &[&str],
) -> DesktopTaskRequest {
    DesktopTaskRequest {
        request_id: "review-verdict".into(),
        operation: DesktopTaskOperation::Review {
            id: id.into(),
            expected_revision: revision.into(),
            complete: false,
            verdict: DesktopReviewVerdict {
                decision: DesktopReviewDecision::Accept,
                rationale: "The report covers the criterion.".into(),
                criteria: vec![DesktopCriterionOutcome {
                    criterion: CRITERION.into(),
                    met: true,
                    evidence: owned(criterion_evidence),
                }],
                evidence: owned(verdict_evidence),
                expected_run_id: None,
                expected_head: None,
                security_review: false,
            },
        },
    }
}

/// The same verdict, bound to `run` as its expected run.
fn bound_to(mut request: DesktopTaskRequest, run: Option<&str>) -> DesktopTaskRequest {
    if let DesktopTaskOperation::Review { verdict, .. } = &mut request.operation {
        verdict.expected_run_id = run.map(Into::into);
    }
    request
}

fn revision(runtime: &Run, id: &str) -> String {
    task::desktop_task_snapshot(runtime, id, &operator())
        .expect("snapshot")
        .revision
}

fn write(runtime: &Run, request: DesktopTaskRequest) -> Result<(), OrbitError> {
    task::desktop_task_write(runtime, request, None, None, &operator()).map(|_| ())
}

fn a_refused_artifact_reference_is_named_with_the_accepted_forms_scenario() {
    let (_root, runtime, repo_root) = test_runtime();
    let id = task_in_review(&runtime, &repo_root);
    let rev = revision(&runtime, &id);
    for entry in ["artifact:notes.md", "looks good to me"] {
        let refused = write(
            &runtime,
            review(
                &id,
                &rev,
                &["execution_summary", entry],
                &["execution_summary"],
            ),
        )
        .expect_err("an unresolvable verdict entry is refused");
        let message = refused.to_string();
        assert!(
            message.contains("review evidence must reference current"),
            "{entry}: {message}"
        );
        assert!(
            message.contains(&format!("{entry:?}")),
            "{entry}: the refusal names the rejected entry: {message}"
        );
        for form in [
            "`execution_summary`",
            "`orbit task show`",
            "`artifact:`",
            "external reference URL",
            "linked pull request URL",
            "run ID",
        ] {
            assert!(message.contains(form), "{entry}: missing {form}: {message}");
        }
    }
    // The refusal happens before any mutation, so the task stays in review.
    assert_eq!(
        task::get_task(runtime.stored(), &id).unwrap().status,
        TaskStatus::Review
    );
}

fn a_refused_criterion_citation_names_the_criterion_scenario() {
    let (_root, runtime, repo_root) = test_runtime();
    let id = task_in_review(&runtime, &repo_root);
    let rev = revision(&runtime, &id);
    let refused = write(
        &runtime,
        review(&id, &rev, &["execution_summary"], &["artifact:notes.md"]),
    )
    .expect_err("a criterion citing an unresolvable entry is refused");
    let message = refused.to_string();
    // The verdict-level evidence passed, so the criterion refusal is the one.
    assert!(
        !message.contains("review evidence must reference current"),
        "{message}"
    );
    assert!(
        message.contains(&format!("acceptance criterion 1 \"{CRITERION}\"")),
        "the refusal names the criterion: {message}"
    );
    assert!(message.contains("\"artifact:notes.md\""), "{message}");
    assert!(message.contains("`execution_summary`"), "{message}");
}

fn an_execution_summary_with_a_non_empty_summary_is_accepted_scenario() {
    let (_root, runtime, repo_root) = test_runtime();
    let id = task_in_review(&runtime, &repo_root);
    let rev = revision(&runtime, &id);
    write(
        &runtime,
        review(&id, &rev, &["execution_summary"], &["execution_summary"]),
    )
    .expect("a verdict citing the non-empty execution summary is accepted");
    assert_eq!(
        task::get_task(runtime.stored(), &id).unwrap().status,
        TaskStatus::Review
    );
}

fn a_refused_run_binding_names_the_current_run_scenario() {
    let (_root, runtime, repo_root) = test_runtime();
    let id = task_in_review(&runtime, &repo_root);
    let evidence = ["execution_summary"];

    // Before any run is bound, a verdict that names one is refused, and the
    // refusal says the expected run must be null.
    let unbound = write(
        &runtime,
        bound_to(
            review(&id, &revision(&runtime, &id), &evidence, &evidence),
            Some("jrun-stale"),
        ),
    )
    .expect_err("a verdict naming a run on an unbound task is refused");
    assert!(
        unbound
            .to_string()
            .contains("so expected_run_id must be null"),
        "{unbound}"
    );

    orbit_core::test_support::EngineHost::new(&runtime)
        .apply_task_automation_update(
            &id,
            TaskAutomationUpdate {
                job_run_id: Some(RUN.into()),
                ..TaskAutomationUpdate::default()
            },
        )
        .expect("bind the current run");

    // Once bound, a verdict that omits the run or names another one is refused,
    // and the refusal names the current run.
    let rev = revision(&runtime, &id);
    for stale in [None, Some("jrun-superseded")] {
        let refused = write(
            &runtime,
            bound_to(review(&id, &rev, &evidence, &evidence), stale),
        )
        .expect_err("a verdict not bound to the current run is refused");
        let message = refused.to_string();
        assert!(
            message.contains("reviewed run binding changed"),
            "{stale:?}: {message}"
        );
        assert!(
            message.contains(&format!("the current run {RUN}")),
            "{stale:?}: the refusal names the current run: {message}"
        );
    }

    // A verdict bound to the current run passes the binding check.
    write(
        &runtime,
        bound_to(review(&id, &rev, &evidence, &evidence), Some(RUN)),
    )
    .expect("a verdict bound to the current run is accepted");
}

crate::scenario_table!(
    desktop_review_verdict_scenarios,
    a_refused_artifact_reference_is_named_with_the_accepted_forms_scenario,
    a_refused_criterion_citation_names_the_criterion_scenario,
    an_execution_summary_with_a_non_empty_summary_is_accepted_scenario,
    a_refused_run_binding_names_the_current_run_scenario
);
