//! A `source_repair` run that stops after `worktree_setup` must leave the
//! unresolved completion hold unresolved: the stop events the real writers
//! record are the ones the hold reader recognizes.

use orbit_core::adapter::tool_execution::run_tool_as_human;
use orbit_core::app::run::finalize_job_run_with_reservation_cleanup;
use orbit_core::app::task::{self, TaskUpdateParams};
use orbit_engine::{RunLifecycle, TaskAutomationUpdate, execute_deterministic_action};
use orbit_store::contract::TaskReservationReleaseReason;
use orbit_types::task::{TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{
    CompletionHold, CompletionHoldField, JobRunState, current_completion_hold,
    unresolved_source_repair_completion_hold,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;

use super::adoption_conflict::conflict_incident_after;
use super::completion_hold_continuity::{configure_completion_hold_rules, seed_completion_hold};
use super::inline_publication::{rework, supported_incident};
use super::publication::Publication;
use super::published_owner::{checkpoint, get_task, host};
use super::*;

const RULE: &str = "canon-security-paths";

fn hold_source_txt(f: &mut Fixture) {
    configure_completion_hold_rules(
        f,
        "[[completion.hold]]\nname = \"canon-security-paths\"\npaths = [\"source.txt\"]\n",
    );
    let hold = CompletionHold {
        rule: RULE.into(),
        field: CompletionHoldField::Paths,
        pattern: "source.txt".into(),
        matched: "source.txt".into(),
        matched_task_id: None,
        run_id: f.source.run_id.clone(),
    };
    seed_completion_hold(f, &hold);
}

fn history(f: &Fixture) -> Vec<TaskHistoryEntry> {
    task::get_task_history(f.runtime.stored(), &f.task).unwrap()
}

fn last_transition_event(f: &Fixture) -> String {
    history(f)
        .iter()
        .rev()
        .find(|entry| entry.to_status.is_some())
        .map(|entry| entry.event.clone())
        .unwrap()
}

fn move_task(f: &Fixture, status: TaskStatus) {
    task::update_task_as_human(
        &f.runtime,
        &f.task,
        TaskUpdateParams {
            status: Some(status),
            ..Default::default()
        },
        "operator".into(),
    )
    .unwrap();
}

/// A blocked or backlog task returns to review only by an operator's forced
/// update.
fn force_to_review(f: &Fixture) {
    task::force_update_task_with_identity(
        &f.runtime,
        &f.task,
        TaskUpdateParams {
            status: Some(TaskStatus::Review),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
}

/// The stopped task still carries the hold, and its return to review shows it.
fn assert_blocked_keeps_hold(f: &Fixture, event: &str) {
    assert_eq!(get_task(f, &f.task).status, TaskStatus::Blocked);
    assert_eq!(last_transition_event(f), event);
    assert_eq!(
        unresolved_source_repair_completion_hold(TaskStatus::Blocked, &history(f))
            .map(|hold| hold.rule.as_str()),
        Some(RULE),
        "{event} must not release the completion hold"
    );
}

fn assert_review_holds(f: &Fixture, route: &str) {
    assert_eq!(get_task(f, &f.task).status, TaskStatus::Review, "{route}");
    assert_eq!(
        current_completion_hold(TaskStatus::Review, &history(f)).map(|hold| hold.rule.as_str()),
        Some(RULE),
        "{route}: the task returned to review without its completion hold"
    );
}

/// Advance `origin/main` against the candidate and run the real `sync_base`
/// rebase, which stops on the conflict and leaves it in the run's checkout.
fn conflict_in_sync_base(f: &Fixture, run_id: &str, checkout: &Path, setup: &Value) {
    let on = git(&f.repo, &["branch", "--show-current"]);
    git(&f.repo, &["checkout", "-q", "main"]);
    std::fs::write(f.repo.join("source.txt"), "conflicting base advance\n").unwrap();
    git(&f.repo, &["add", "source.txt"]);
    git(&f.repo, &["commit", "-qm", "conflicting base advance"]);
    git(&f.repo, &["push", "-q", "origin", "main"]);
    git(&f.repo, &["checkout", "-q", &on]);

    let mut input = json!({
        "job_run_id": run_id,
        "completed_task_ids": [f.task],
        "workspace_path": checkout,
        "head": f.branch,
        "branch": f.branch,
        "base": "main",
        "base_ref": setup["base_ref"],
        "base_sha": setup["base_sha"],
    });
    let prepared = f.action("pr_prepare", input.clone());
    checkpoint(f, run_id, 4, "prepare_branch", prepared.clone());

    for (key, value) in prepared.as_object().unwrap() {
        input[key] = value.clone();
    }
    let error = execute_deterministic_action(
        &orbit_core::test_support::EngineHost::new(&f.runtime).with_run_id(run_id),
        "git_rebase",
        &json!({}),
        &input,
        false,
        &HashMap::new(),
        None,
    )
    .expect_err("the rebase must stop on the conflict");
    assert_eq!(
        git(checkout, &["diff", "--name-only", "--diff-filter=U"]),
        "source.txt",
        "{error}"
    );
}

/// Admit one repair of a held review task, run its real setup and commit, then
/// its real `pr_failure_handoff`, after either a failed validation or a
/// conflicting `sync_base`.
fn publishing_handoff(conflict: bool) -> Fixture {
    let (mut f, _, _) = supported_incident();
    hold_source_txt(&mut f);
    let admitted = run_tool_as_human(&f.runtime, "orbit.workflow.run.resume", rework(&f)).unwrap();
    let run_id = admitted["run_id"].as_str().unwrap().to_string();
    f.wait(&run_id);
    f.start_actions(&run_id);

    let setup = f.action(
        "worktree_setup",
        json!({
            "job_run_id": run_id,
            "run_id": run_id,
            "task_ids": [f.task],
            "base": "main",
            "base_sync": "remote",
        }),
    );
    checkpoint(&f, &run_id, 0, "worktree", setup.clone());
    let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
    let resumed = f.action(
        "candidate_resume",
        json!({
            "job_run_id": run_id,
            "task_ids": [f.task],
            "workspace_path": checkout,
            "base_sha": setup["base_sha"],
        }),
    );
    checkpoint(&f, &run_id, 1, "resume_candidate", resumed);
    std::fs::write(checkout.join("repair-note.txt"), "partial repair\n").unwrap();
    host(&f)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                execution_summary: Some("Outcome: success\nChanges: partial repair.".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let commit = f.action(
        "git_commit",
        json!({
            "job_run_id": run_id,
            "scope": "all",
            "workspace_path": checkout,
            "base_sha": setup["base_sha"],
            "base_ref": setup["base_ref"],
        }),
    );
    checkpoint(&f, &run_id, 3, "commit", commit);
    if conflict {
        conflict_in_sync_base(&f, &run_id, &checkout, &setup);
    }
    let failed_step = if conflict { "sync_base" } else { "validate" };

    let conflicting_paths = conflict.then(|| json!(["source.txt"]));
    finish_through_handoff(&f, &run_id, failed_step, conflicting_paths);
    f
}

/// Run the failing repair's real `pr_failure_handoff` from its recorded
/// checkpoints, then end the run as failed through the real finalizer.
fn finish_through_handoff(
    f: &Fixture,
    run_id: &str,
    failed_step: &str,
    conflicting_paths: Option<Value>,
) {
    let run = orbit_core::app::run::show_job_run_observed(f.runtime.stored(), run_id).unwrap();
    let state = orbit_core::app::run::read_run_state(f.runtime.stored(), run_id)
        .unwrap()
        .unwrap();
    let mut input = json!({
        "run_id": run_id,
        "failed_step_id": failed_step,
        "activity_name": failed_step,
        "error_code": "execution",
        "error_message": "the step failed",
        "job_input": run.input,
        "pipeline": state.pipeline,
    });
    let expected = match conflicting_paths {
        Some(paths) => {
            input["conflicting_paths"] = paths;
            "blocked_conflict_pr"
        }
        None => "blocked_failure_pr",
    };
    let handoff = f.action("pr_failure_handoff", input);
    assert_eq!(handoff["decision"], expected, "{handoff}");

    let mut state = orbit_core::app::run::read_run_state(f.runtime.stored(), run_id)
        .unwrap()
        .unwrap();
    state.record_failure_activity("pr_failure_handoff".into(), failed_step.into(), handoff);
    orbit_core::app::run::write_run_state(f.runtime.stored(), run_id, &state).unwrap();
    finalize_job_run_with_reservation_cleanup(
        &f.runtime,
        run_id,
        JobRunState::Failed,
        chrono::Utc::now(),
        None,
        TaskReservationReleaseReason::RunTerminal,
    )
    .unwrap();
}

/// The repair pushes its new head, a `no-drain` tag written mid-run makes
/// `pr_open` refuse the publication, and the failure handoff blocks the task.
fn a_refused_publication_handed_off_keeps_the_hold() {
    let p = Publication::prepared(hold_source_txt, |_, _, _| {});
    task::update_task_with_identity(
        &p.f.runtime,
        &p.f.task,
        TaskUpdateParams {
            tags: Some(vec!["no-drain".into()]),
            ..Default::default()
        },
        Some("claude".into()),
        None,
    )
    .unwrap();
    let error = p.open().unwrap_err().to_string();
    assert!(error.contains("task meaning changed"), "{error}");
    let refused = history(&p.f);
    assert!(
        refused
            .iter()
            .any(|entry| entry.event == "source_repair_publication_refused")
    );
    assert_eq!(
        current_completion_hold(TaskStatus::InProgress, &refused).map(|hold| hold.rule.as_str()),
        Some("canon-security-paths"),
        "the repair still carries the hold when its publication is refused"
    );

    // The forge has the pushed head by the time the handoff reads it, and
    // answers the handoff's listing too.
    std::fs::remove_file(p.f._root.path().join("bin/git")).unwrap();
    std::fs::write(
        p.f._root.path().join("bin/gh"),
        format!(
            "#!/bin/sh\ncase \"$1 $2\" in\n'pr list') printf '['; cat '{0}'; printf ']' ;;\n\
             'pr view') cat '{0}' ;;\n*) exit 99 ;;\nesac\n",
            p.f.answer.display()
        ),
    )
    .unwrap();
    std::fs::write(&p.f.answer, p.current.to_string()).unwrap();
    checkpoint(&p.f, &p.id, 0, "worktree", p.setup.clone());
    checkpoint(&p.f, &p.id, 3, "commit", p.commit.clone());
    finish_through_handoff(&p.f, &p.id, "pr_open", None);

    assert_blocked_keeps_hold(&p.f, "pr_failure_handoff");
    force_to_review(&p.f);
    assert_review_holds(&p.f, "after a refused publication");
}

fn published_failure_handoff_keeps_the_hold() {
    let f = publishing_handoff(false);
    assert_blocked_keeps_hold(&f, "pr_failure_handoff");
    force_to_review(&f);
    assert_review_holds(&f, "failure handoff, returned to review");
}

fn published_conflict_block_keeps_the_hold() {
    let f = publishing_handoff(true);
    assert_blocked_keeps_hold(&f, "pr_conflict_blocked");
    force_to_review(&f);
    assert_review_holds(&f, "conflict block, returned to review");
}

/// A real conflicting adoption, stopped by its own `pr_failure_handoff` or,
/// once final recovery has settled, by final recovery's escalation. Both leave
/// the published head untouched, so `recover` applies.
fn adoption_conflict_stops_keep_the_hold_through_review_and_recover() {
    for (settled, event) in [
        (false, "pr_failure_handoff"),
        (true, "final_recovery_escalated"),
    ] {
        // `recover` takes only a run whose final recovery has settled.
        for &recover in if settled {
            &[false, true][..]
        } else {
            &[false]
        } {
            let incident = conflict_incident_after(settled, false, hold_source_txt);
            let f = &incident.fixture;
            assert_blocked_keeps_hold(f, event);
            if recover {
                let recovered = run_tool_as_human(
                    &f.runtime,
                    "orbit.workflow.run.resume",
                    f.request("recover"),
                )
                .unwrap();
                assert_eq!(recovered["status"], "review", "{recovered}");
                assert_eq!(recovered["completion_hold_restored"], true, "{recovered}");
                assert_review_holds(f, &format!("{event}, recover"));
            } else {
                force_to_review(f);
                assert_review_holds(f, &format!("{event}, forced to review"));
            }
        }
    }
}

fn an_ordinary_status_change_after_a_managed_stop_releases_the_hold() {
    let f = publishing_handoff(false);
    move_task(&f, TaskStatus::InProgress);
    assert_eq!(
        unresolved_source_repair_completion_hold(TaskStatus::InProgress, &history(&f)),
        None
    );
    move_task(&f, TaskStatus::Review);
    assert_eq!(
        current_completion_hold(TaskStatus::Review, &history(&f)),
        None
    );
}

/// The real operator requeue records a person's actor, so it releases the hold
/// a managed stop kept.
fn an_operator_requeue_after_a_managed_stop_releases_the_hold() {
    let incident = conflict_incident_after(true, false, hold_source_txt);
    let f = &incident.fixture;
    assert_blocked_keeps_hold(f, "final_recovery_escalated");
    task::requeue_task_as_operator(
        &f.runtime,
        &f.task,
        "implement afresh",
        task::OperatorRequeueDisposition::DiscardCandidate,
        None,
    )
    .unwrap();
    assert_eq!(last_transition_event(f), "operator_requeued");
    assert_eq!(
        unresolved_source_repair_completion_hold(TaskStatus::Backlog, &history(f)),
        None
    );
}

fn closing_a_held_task_releases_the_hold() {
    let f = publishing_handoff(false);
    force_to_review(&f);
    assert_review_holds(&f, "before release");
    move_task(&f, TaskStatus::Done);
    assert_eq!(
        unresolved_source_repair_completion_hold(TaskStatus::Done, &history(&f)),
        None
    );
}

crate::scenario_table!(
    completion_hold_stop_scenarios,
    published_failure_handoff_keeps_the_hold,
    published_conflict_block_keeps_the_hold,
    a_refused_publication_handed_off_keeps_the_hold,
    adoption_conflict_stops_keep_the_hold_through_review_and_recover,
    an_ordinary_status_change_after_a_managed_stop_releases_the_hold,
    an_operator_requeue_after_a_managed_stop_releases_the_hold,
    closing_a_held_task_releases_the_hold,
);
