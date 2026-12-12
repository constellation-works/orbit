//! A `friction_reported` decision names an existing report by the public
//! reference every other surface accepts, within the task's own workspace.

use orbit_core::app::task;
use orbit_core::app::task::{FinalRecoveryCompletion, FinalRecoveryOutcome, FinalRecoveryRequest};
use orbit_core::runtime::OrbitRuntime;
use serde_json::{Value, json};

use super::{Fixture, fixture};

const RUN: &str = "jrun-friction-reference";

const HUMAN_ACTION: &str = "Fix the review gate, then requeue the task.";

fn request(fixture: &Fixture, task: &str) -> FinalRecoveryRequest {
    let observed = task::final_recovery_revision(
        fixture.runtime.stored(),
        &task::get_task(fixture.runtime.stored(), task).unwrap(),
    )
    .unwrap();
    FinalRecoveryRequest {
        task_id: task.to_string(),
        run_id: RUN.to_string(),
        observed,
        repo_root: fixture.repo.clone(),
        base_ref: "main".to_string(),
        completion: FinalRecoveryCompletion::Review,
        requeue_bound: Default::default(),
    }
}

fn existing(reference: &str) -> Value {
    json!({
        "decision": "friction_reported",
        "friction_id": reference,
        "human_action": HUMAN_ACTION,
    })
}

fn apply(fixture: &Fixture, task: &str, decision: &Value) -> FinalRecoveryOutcome {
    task::apply_final_recovery(
        fixture.runtime.run(),
        &request(fixture, task),
        Some(decision),
    )
    .unwrap()
}

fn add_friction(runtime: &OrbitRuntime, body: &str) -> Value {
    orbit_core::adapter::tool_execution::run_tool(
        runtime.run(),
        "orbit.friction.add",
        json!({"body": body, "model": "codex"}),
    )
    .unwrap()
}

fn friction_count(runtime: &OrbitRuntime) -> usize {
    orbit_core::adapter::tool_execution::run_tool(runtime.run(), "orbit.friction.list", json!({}))
        .unwrap()
        .as_array()
        .unwrap()
        .len()
}

/// The outcome and the escalation the task recorded, without the run's own
/// identity, so two decisions compare by what a human is asked to do.
fn recorded(fixture: &Fixture, task: &str) -> (String, String) {
    (fixture.status(task), fixture.comments_text(task))
}

fn a_canonical_reference_records_the_report_a_monthly_id_records() {
    let fixture = fixture("[\"sol\"]");
    let report = add_friction(&fixture.runtime, "The review gate refuses a valid diff.");
    let monthly = report["id"].as_str().unwrap().to_string();
    let canonical = report["canonical_id"].as_str().unwrap().to_string();
    assert!(canonical.starts_with("FR-"), "{report}");

    let by_monthly = fixture.task();
    let by_canonical = fixture.task();
    let outcome = apply(&fixture, &by_monthly, &existing(&monthly));
    assert!(
        matches!(outcome, FinalRecoveryOutcome::Escalated { reason: None }),
        "{outcome:?}"
    );
    let outcome = apply(&fixture, &by_canonical, &existing(&canonical));
    assert!(
        matches!(outcome, FinalRecoveryOutcome::Escalated { reason: None }),
        "a canonical reference takes the normal handoff: {outcome:?}"
    );

    let (status, comments) = recorded(&fixture, &by_canonical);
    assert_eq!(status, "blocked");
    assert!(
        comments.contains(&format!("friction {monthly}")),
        "{comments}"
    );
    assert!(comments.contains(HUMAN_ACTION), "{comments}");
    assert!(!comments.contains("invalid input"), "{comments}");
    assert_eq!(
        recorded(&fixture, &by_canonical).0,
        recorded(&fixture, &by_monthly).0
    );
    assert_eq!(friction_count(&fixture.runtime), 1, "no report is filed");
}

fn an_unknown_canonical_reference_is_a_scoped_not_found_that_files_nothing() {
    let fixture = fixture("[\"sol\"]");
    add_friction(&fixture.runtime, "The only report.");
    let task = fixture.task();

    let outcome = apply(&fixture, &task, &existing("FR-9999"));
    let FinalRecoveryOutcome::Escalated {
        reason: Some(reason),
    } = outcome
    else {
        panic!("an unknown reference is refused: {outcome:?}");
    };
    assert!(reason.starts_with("friction_reported refused:"), "{reason}");
    assert!(reason.contains("FR-9999"), "{reason}");
    assert!(!reason.contains("must match"), "{reason}");
    assert_eq!(friction_count(&fixture.runtime), 1);
}

fn another_workspaces_canonical_reference_reads_like_a_missing_one() {
    let fixture = fixture("[\"sol\"]");
    let own = add_friction(&fixture.runtime, "Own report.");

    // A second workspace on the same hub root holds a report of its own.
    let other_repo = fixture.repo.parent().unwrap().join("other");
    std::fs::create_dir_all(other_repo.join(".orbit")).unwrap();
    std::fs::copy(
        fixture.repo.join(".orbit/config.toml"),
        other_repo.join(".orbit/config.toml"),
    )
    .unwrap();
    let other =
        orbit_core::composition::from_roots(&fixture.global, &other_repo.join(".orbit")).unwrap();
    assert_ne!(
        other.workspace_id().unwrap(),
        fixture.runtime.workspace_id().unwrap()
    );
    let foreign = add_friction(&other, "SECRET foreign details.");
    let canonical = foreign["canonical_id"].as_str().unwrap().to_string();
    assert_ne!(foreign["canonical_id"], own["canonical_id"]);

    let task = fixture.task();
    let outcome = apply(&fixture, &task, &existing(&canonical));
    let FinalRecoveryOutcome::Escalated {
        reason: Some(reason),
    } = outcome
    else {
        panic!("a foreign reference is refused: {outcome:?}");
    };
    assert!(reason.starts_with("friction_reported refused:"), "{reason}");
    assert!(!reason.contains("SECRET"), "{reason}");
    assert!(!reason.contains("must match"), "{reason}");
    let comments = fixture.comments_text(&task);
    assert!(!comments.contains("SECRET"), "{comments}");

    // Neither workspace gained or lost a report, and the foreign one is untouched.
    assert_eq!(friction_count(&fixture.runtime), 1);
    assert_eq!(friction_count(&other), 1);
    let after = orbit_core::adapter::tool_execution::run_tool(
        other.run(),
        "orbit.friction.show",
        json!({"id": foreign["id"]}),
    )
    .unwrap();
    assert_eq!(after["status"], foreign["status"]);
    assert_eq!(after["body"], foreign["body"]);
    assert_eq!(after["updated_at"], foreign["updated_at"]);
}

fn a_new_report_is_still_filed_against_the_task() {
    let fixture = fixture("[\"sol\"]");
    let task = fixture.task();
    let decision = json!({
        "decision": "friction_reported",
        "friction_title": "Review gate refuses a valid diff",
        "friction_body": "The gate reported a finding its own diff disproves.",
        "human_action": HUMAN_ACTION,
    });

    let outcome = apply(&fixture, &task, &decision);
    assert!(
        matches!(outcome, FinalRecoveryOutcome::Escalated { reason: None }),
        "{outcome:?}"
    );
    assert_eq!(fixture.status(&task), "blocked");
    let reports = orbit_core::adapter::tool_execution::run_tool(
        fixture.runtime.run(),
        "orbit.friction.list",
        json!({}),
    )
    .unwrap();
    let [report] = reports.as_array().unwrap().as_slice() else {
        panic!("one report is filed: {reports}");
    };
    assert_eq!(report["during_task"], task.as_str());
    assert!(fixture.comments_text(&task).contains(HUMAN_ACTION));
}

crate::scenario_table!(
    friction_reference_scenarios,
    a_canonical_reference_records_the_report_a_monthly_id_records,
    an_unknown_canonical_reference_is_a_scoped_not_found_that_files_nothing,
    another_workspaces_canonical_reference_reads_like_a_missing_one,
    a_new_report_is_still_filed_against_the_task
);
