//! An unresolved completion hold survives every entry into `blocked` or
//! `backlog` that is not a person's release, whether or not Orbit knows the
//! event. The spellings are literal on purpose: they are persisted history.

use TaskStatus::{Backlog, Blocked, Done, InProgress, Review};
use chrono::Utc;
use orbit_types::identity::{RecordActor, RecordActorKind};
use orbit_types::task::{TaskDecision, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{
    COMPLETION_HELD_EVENT, COMPLETION_HOLD_RECONCILED_EVENT, CompletionHold, CompletionHoldField,
    SOURCE_REPAIR_READMITTED, unresolved_source_repair_completion_hold,
};

/// Events automation writes, with the status each moves the task to, and one
/// nobody knows.
const STOPS: &[(&str, TaskStatus)] = &[
    ("an_event_nobody_knows", Blocked),
    ("an_event_nobody_knows", Backlog),
    ("workflow_run_failed", Blocked),
    ("workflow_run_interrupted", Blocked),
    ("workflow_run_cancelled", Backlog),
    ("footprint_unavailable_requeued", Backlog),
    ("baseline_red_hold", Backlog),
    ("provider_failure_hold", Backlog),
    ("upgrade_pending_requeued", Backlog),
    ("upgrade_readmission_exhausted", Blocked),
    ("forge_unavailable_expired", Blocked),
    ("pr_failure_handoff", Blocked),
    ("pr_conflict_blocked", Blocked),
    ("pr_foreign_rebase_refused", Blocked),
    ("task_blocked_by_agent", Blocked),
    ("validation_environment_blocked", Blocked),
    ("steering_unconsumed", Blocked),
    ("review_gate_escalation", Blocked),
    ("review_timeout_incomplete", Backlog),
    ("review_timeout_requeue_exhausted", Blocked),
    ("review_evidence_received", Backlog),
    ("review_evidence_findings", Backlog),
    ("review_repair_after_merge", Blocked),
    ("final_recovery_escalated", Blocked),
    ("final_recovery_requeued", Backlog),
    // A claimed run's own events.
    ("claim_failed", Blocked),
    ("claim_released", Backlog),
    ("landing_stopped", Blocked),
];

/// The events a person releases a hold with.
const RELEASES: &[&str] = &[
    "status_changed",
    "forced",
    "operator_requeued",
    "candidate_discarded",
];

const NOT_A_PERSON: &[Option<RecordActorKind>] = &[
    Some(RecordActorKind::AgentSession),
    Some(RecordActorKind::JobRun),
    Some(RecordActorKind::Routine),
    Some(RecordActorKind::Unknown),
    None,
];

fn hold() -> CompletionHold {
    CompletionHold {
        rule: "canon-security-paths".into(),
        field: CompletionHoldField::Paths,
        pattern: "docs/standards/**".into(),
        matched: "docs/standards/STD-01.md".into(),
        matched_task_id: None,
        run_id: "jrun-pub".into(),
    }
}

fn entry(event: &str, actor: Option<RecordActorKind>) -> TaskHistoryEntry {
    let mut entry = TaskHistoryEntry::new(Utc::now(), "writer", event);
    entry.actor = actor.map(|kind| Box::new(RecordActor::new(kind, "writer")));
    entry
}

fn moved(
    event: &str,
    actor: Option<RecordActorKind>,
    from: TaskStatus,
    to: TaskStatus,
) -> TaskHistoryEntry {
    entry(event, actor).with_status_change(Some(from), Some(to))
}

fn by_run(event: &str, from: TaskStatus, to: TaskStatus) -> TaskHistoryEntry {
    moved(event, Some(RecordActorKind::JobRun), from, to)
}

fn held() -> Vec<TaskHistoryEntry> {
    vec![
        by_run("status_changed", InProgress, Review),
        entry(COMPLETION_HELD_EVENT, Some(RecordActorKind::JobRun))
            .with_decision(Some(TaskDecision::CompletionHeld(hold()))),
    ]
}

/// A held task being repaired.
fn repairing() -> Vec<TaskHistoryEntry> {
    let mut history = held();
    history.push(by_run(SOURCE_REPAIR_READMITTED, Review, InProgress));
    history
}

fn stands(history: &[TaskHistoryEntry]) -> bool {
    let status = history
        .iter()
        .rev()
        .find_map(|entry| entry.to_status)
        .expect("a status");
    unresolved_source_repair_completion_hold(status, history) == Some(&hold())
}

#[test]
fn every_event_that_is_not_a_release_keeps_the_hold() {
    for &(event, to) in STOPS {
        for (route, mut history, from) in [
            ("repair", repairing(), InProgress),
            ("review", held(), Review),
        ] {
            history.push(by_run(event, from, to));
            assert!(
                stands(&history),
                "{event} to {to} from {route} released the hold"
            );
        }
    }
}

#[test]
fn a_person_releases_the_hold_and_nobody_else_does() {
    for &event in RELEASES {
        for from_status in [InProgress, Review] {
            let mut history = match from_status {
                Review => held(),
                _ => repairing(),
            };
            history.push(by_run("pr_failure_handoff", from_status, Blocked));

            for &actor in NOT_A_PERSON {
                let mut kept = history.clone();
                kept.push(moved(event, actor, Blocked, Backlog));
                assert!(stands(&kept), "{event} by {actor:?} released the hold");
            }

            let mut released = history.clone();
            released.push(moved(event, Some(RecordActorKind::Human), Blocked, Backlog));
            assert!(!stands(&released), "a person's {event} kept the hold");
            // Later automation does not revive it.
            released.push(by_run("an_event_nobody_knows", Backlog, Blocked));
            assert!(
                !stands(&released),
                "a released hold came back after {event}"
            );
        }
    }
}

#[test]
fn a_persons_candidate_discard_releases_the_hold_without_a_status_change() {
    let mut history = repairing();
    history.push(by_run("pr_failure_handoff", InProgress, Blocked));
    history.push(entry("candidate_discarded", Some(RecordActorKind::Human)));
    assert!(!stands(&history));
}

#[test]
fn a_status_outside_blocked_and_backlog_ends_the_chain() {
    for (event, to) in [
        ("completed", Done),
        ("status_changed", TaskStatus::Archived),
        ("status_changed", TaskStatus::Rejected),
        ("started", InProgress),
    ] {
        let mut history = repairing();
        history.push(by_run("pr_failure_handoff", InProgress, Blocked));
        history.push(by_run(event, Blocked, to));
        history.push(by_run("workflow_run_failed", to, Blocked));
        assert!(
            !stands(&history),
            "the hold came back after {event} to {to}"
        );
    }
}

/// A repair pushed its head, `pr_open` was refused after an operator's
/// `no-drain` write, and the failure handoff blocked the task.
#[test]
fn a_refused_publication_handed_off_keeps_the_hold() {
    let agent = Some(RecordActorKind::AgentSession);
    let run = Some(RecordActorKind::JobRun);
    let mut history = held();
    history.extend([
        entry("source_repair_reserved", Some(RecordActorKind::Unknown)),
        moved(
            SOURCE_REPAIR_READMITTED,
            Some(RecordActorKind::Unknown),
            Review,
            InProgress,
        ),
        entry("source_repair_linked", Some(RecordActorKind::Unknown)),
        entry("candidate_resume", run),
        entry("tags_changed", agent),
        entry("hold_set", agent),
        entry("updated", run),
        entry("source_repair_publication_refused", run),
        entry("final_recovery_decided", Some(RecordActorKind::Routine)),
        by_run("pr_failure_handoff", InProgress, Blocked),
    ]);
    assert!(stands(&history));
}

/// A recorded reconciliation releases the hold for good: no later stop revives
/// it.
#[test]
fn a_reconciled_hold_stays_released_through_a_managed_stop() {
    let mut history = held();
    history.push(
        entry(COMPLETION_HOLD_RECONCILED_EVENT, None).with_decision(Some(
            TaskDecision::CompletionHoldReconciled {
                run_id: "jrun-pub".into(),
                pr_number: "17".into(),
                head_sha: "abc".into(),
                provenance: Default::default(),
                reconciled_by: None,
            },
        )),
    );
    history.push(by_run("pr_failure_handoff", Review, Blocked));
    assert!(!stands(&history));
}
