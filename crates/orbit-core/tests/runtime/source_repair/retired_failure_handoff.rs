//! A `[BLOCKED]` pull request published by `pr_failure_handoff` that an
//! operator discarded, followed by an owner-local attempt that stopped
//! without publishing: the retained `github-pr` reference is retired, so
//! the task is not treated as holding an unbound publication. A reference
//! no pre-discard checkpoint names stays unbound.

use orbit_core::app::task;
use orbit_core::app::task::TaskUpdateParams;
use orbit_types::task::CANDIDATE_DISCARDED_EVENT;
use std::sync::Arc;

use super::decision_answer::{answer, park_source, recorded_by_anyone};
use super::handoff_requeue::{delivery_forge, status};
use super::held_observation::{apply_interrupted, open_request};
use super::published_owner::{next, save_run};
use super::*;

/// Rewrite the fixture's published source so its pull request came from a
/// `[BLOCKED]` failure handoff: no `push` or `pr_open` checkpoint, and a
/// `pr_failure_handoff` checkpoint recording `pr_number` for the task.
fn republish_through_failure_handoff(f: &mut Fixture, historical: &str, pr_number: Value) {
    // The fixture's illustrative historical run also recorded `pr_open` for
    // pull request 17, which would retire the reference on its own.
    let mut earlier = orbit_core::app::run::read_run_state(f.runtime.stored(), historical)
        .unwrap()
        .unwrap();
    for key in ["push", "pr_open"] {
        earlier.pipeline.as_object_mut().unwrap().remove(key);
    }
    orbit_core::app::run::write_run_state(f.runtime.stored(), historical, &earlier).unwrap();
    let mut state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    for key in ["push", "pr_open"] {
        state.pipeline.as_object_mut().unwrap().remove(key);
    }
    state.record_failure_activity(
        "pr_failure_handoff".into(),
        "complete_pr".into(),
        json!({
            "phase": "failure_handoff",
            "decision": "blocked_failure_pr",
            "failed_step_id": "complete_pr",
            "task_id": f.task,
            "pr_number": pr_number,
        }),
    );
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state).unwrap();
}

/// A delivery whose `[BLOCKED]` failure-handoff pull request 17 an operator
/// discarded, followed by a fresh owner-local attempt that stopped without
/// publishing. The handoff recorded its pull request as `recorded_number`.
fn retired_failure_handoff_fixture(recorded_number: Value) -> Fixture {
    let mut f = Fixture::new();
    let historical = f.source.run_id.clone();
    super::published_owner::publication(&mut f);
    republish_through_failure_handoff(&mut f, &historical, recorded_number);
    let forge = delivery_forge(&f);
    f.runtime = orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), Arc::new(forge));
    park_source(&mut f, JobRunState::Interrupted, false);
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Blocked),
                ..Default::default()
            },
        )
        .unwrap();
    task::update_task_as_human(
        &f.runtime,
        &f.task,
        TaskUpdateParams {
            status: Some(TaskStatus::Backlog),
            discard_candidate: true,
            ..Default::default()
        },
        "human".into(),
    )
    .unwrap();
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::InProgress),
                ..Default::default()
            },
        )
        .unwrap();
    let (run, _) = next(&f);
    f.source = run;
    park_source(&mut f, JobRunState::Interrupted, false);
    // The worker died: a live pid would make the run unsettled, and every
    // candidate check would stop at that before reading the publication.
    let mut dead = f.source.clone();
    dead.pid = None;
    dead.pid_start_time = None;
    save_run(&f, &dead);
    f.source = dead;
    f
}

fn block(f: &Fixture) {
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Blocked),
                ..Default::default()
            },
        )
        .unwrap();
}

fn rewrite_option_discloses_discard(f: &Fixture) -> bool {
    apply_interrupted(
        f,
        json!({
            "decision": "decide", "summary": "Choose a recovery",
            "options": [{"summary": "Rewrite", "consequence": "Retry",
                "rewrite": {"description": "A changed task"},
                "action": {"kind": "requeue"}},
                {"summary": "Reject", "consequence": "Stop", "action": {"kind": "reject"}}],
            "recommended": 1
        }),
    );
    let rewrite = &open_request(f).answers[0];
    let label = rewrite.label.contains("candidate is discarded");
    assert_eq!(
        label,
        rewrite.consequence.contains("candidate is discarded"),
        "{rewrite:?}"
    );
    label
}

fn retired_failure_handoff_rewrite_does_not_discard_again() {
    for recorded in [json!("17"), json!(17)] {
        let f = retired_failure_handoff_fixture(recorded.clone());
        assert!(
            !rewrite_option_discloses_discard(&f),
            "recorded as {recorded}"
        );
        answer(&f, &open_request(&f), "1").unwrap();
        let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
        assert_eq!(task.status, TaskStatus::Backlog);
        assert_eq!(task.description, "A changed task");
        assert_eq!(task.github_pr_number(), Some("17"));
        assert_eq!(recorded_by_anyone(&f, CANDIDATE_DISCARDED_EVENT), 1);
    }
}

fn retired_failure_handoff_allows_a_plain_requeue() {
    let f = retired_failure_handoff_fixture(json!("17"));
    block(&f);
    super::handoff_requeue::requeue(&f, false).unwrap();
    assert_eq!(status(&f), TaskStatus::Backlog);
    assert_eq!(recorded_by_anyone(&f, CANDIDATE_DISCARDED_EVENT), 1);
}

fn retired_failure_handoff_allows_the_transient_infra_requeue() {
    use orbit_types::task::{RecordedFinalRecovery, TaskDecision, TaskHistoryEntry};
    use orbit_types::workflow::{
        TRANSIENT_INFRA_BLOCKED_EVENT, TRANSIENT_INFRA_REQUEUE_REFUSED_EVENT, TransientInfraBlock,
        TransientInfrastructure,
    };
    let f = retired_failure_handoff_fixture(json!("17"));
    let run_id = f.source.run_id.clone();
    let block_note = serde_json::to_string(&TransientInfraBlock {
        schema_version: 1,
        run_id: run_id.clone(),
        failed_step_id: "commit".into(),
        class: TransientInfrastructure::LockBusy,
    })
    .unwrap();
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                append_history: vec![
                    TaskHistoryEntry::new(Utc::now(), "system", "final_recovery").with_decision(
                        Some(TaskDecision::FinalRecovery {
                            run_id,
                            decision: "escalate".into(),
                            outcome: RecordedFinalRecovery::Escalated {
                                reason: None,
                                escalation: None,
                            },
                            fault: Default::default(),
                            fault_evidence: String::new(),
                            fault_judged_by: None,
                        }),
                    ),
                    TaskHistoryEntry::new(Utc::now(), "system", TRANSIENT_INFRA_BLOCKED_EVENT)
                        .with_note(Some(block_note)),
                ],
                ..Default::default()
            },
        )
        .unwrap();
    block(&f);
    assert_eq!(
        task::requeue_cleared_transient_infra_blocks(&f.runtime)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(status(&f), TaskStatus::Backlog);
    assert_eq!(
        recorded_by_anyone(&f, TRANSIENT_INFRA_REQUEUE_REFUSED_EVENT),
        0
    );
}

/// A pull request reference no pre-discard checkpoint names stays unbound.
fn failure_handoff_of_another_pull_request_does_not_retire_the_reference() {
    let f = retired_failure_handoff_fixture(json!("99"));
    assert!(rewrite_option_discloses_discard(&f));
}

crate::scenario_table!(
    retired_failure_handoff_scenarios,
    retired_failure_handoff_rewrite_does_not_discard_again,
    retired_failure_handoff_allows_a_plain_requeue,
    retired_failure_handoff_allows_the_transient_infra_requeue,
    failure_handoff_of_another_pull_request_does_not_retire_the_reference
);
