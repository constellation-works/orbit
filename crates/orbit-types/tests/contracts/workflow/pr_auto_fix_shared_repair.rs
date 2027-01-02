//! Which of several pull requests failing the same way repairs, and which wait.

use chrono::{DateTime, Utc};
use orbit_types::task::{TaskDecision, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{
    JobRunState, PR_AUTO_FIX_ADMITTED_EVENT, PR_AUTO_FIX_BASE_RED_EVENT,
    PR_AUTO_FIX_BASE_REFRESH_EVENT, PR_AUTO_FIX_HEAD_FAILURE_EVENT, PR_AUTO_FIX_OUT_OF_RUN_EVENT,
    PR_AUTO_FIX_PUSHED_EVENT, PR_AUTO_FIX_READ_DEFERRED_EVENT, PR_AUTO_FIX_SHARED_REPAIR_EVENT,
    PR_BASE_UPDATE_RESERVED_EVENT, PrAutoFixFailedCheck, PrAutoFixHeadFailure, PrAutoFixLeadState,
    PrAutoFixSharedRepair, PrAutoFixSharedRepairHold, decide_shared_repair, pr_auto_fix_leads,
};
use serde_json::json;

fn at(second: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000 + second, 0).unwrap()
}

fn failure(pr: &str, signatures: &[&str]) -> PrAutoFixHeadFailure {
    PrAutoFixHeadFailure {
        pr_number: pr.into(),
        failed_head: format!("head-{pr}"),
        base_branch: Some("agent-main".into()),
        run_id: format!("jrun-{pr}"),
        checks: signatures
            .iter()
            .map(|signature| PrAutoFixFailedCheck {
                check: "CI / test".into(),
                step: "Test".into(),
                signature: (*signature).into(),
            })
            .collect(),
        outside_candidate: true,
    }
}

fn admitted(second: i64, failure: &PrAutoFixHeadFailure) -> TaskHistoryEntry {
    TaskHistoryEntry::new(at(second), "system", PR_AUTO_FIX_HEAD_FAILURE_EVENT)
        .with_note(Some(failure.history_note()))
        .with_decision(Some(TaskDecision::PrAutoFixHeadFailure(failure.clone())))
}

/// The task the asked pull request (`failure("2", ..)`) waits for, when its
/// own ledger is `mine` and task `T-1` records `theirs`, both still running.
fn waits_for(
    asked: &PrAutoFixHeadFailure,
    mine: &[TaskHistoryEntry],
    theirs: &[TaskHistoryEntry],
) -> Option<String> {
    let others = pr_auto_fix_leads("T-1", theirs);
    match decide_shared_repair(asked, "T-2", mine, &others, false, &|_| {
        PrAutoFixLeadState::Repairing
    })? {
        PrAutoFixSharedRepair::Wait(hold) => Some(hold.leader.task_id),
        PrAutoFixSharedRepair::Landed(hold) => panic!("nothing landed: {hold:?}"),
    }
}

#[test]
fn two_pull_requests_never_wait_for_each_other() {
    let (first, second) = (failure("1", &["a"]), failure("2", &["a"]));
    let waits = Some("T-1".to_string());

    assert_eq!(waits_for(&second, &[], &[admitted(1, &first)]), waits);
    // Both repair already: the earlier admission leads, and a shared instant
    // falls to the lower task id.
    assert_eq!(
        waits_for(&second, &[admitted(1, &second)], &[admitted(2, &first)]),
        None
    );
    assert_eq!(
        waits_for(&second, &[admitted(2, &second)], &[admitted(1, &first)]),
        waits
    );
    assert_eq!(
        waits_for(&second, &[admitted(1, &second)], &[admitted(1, &first)]),
        waits
    );

    // The first one now waits itself, for a failure the second repairs, so it
    // cannot finish the repair the second would wait for.
    let hold = PrAutoFixSharedRepairHold {
        pr_number: "1".into(),
        failed_head: "head-1b".into(),
        base_branch: "agent-main".into(),
        run_id: "jrun-1".into(),
        leader: pr_auto_fix_leads("T-2", &[admitted(1, &second)])[0]
            .repair
            .clone(),
        checks: first.checks.clone(),
    };
    let held = TaskHistoryEntry::new(at(3), "system", PR_AUTO_FIX_SHARED_REPAIR_EVENT)
        .with_decision(Some(TaskDecision::PrAutoFixSharedRepair(hold)));
    assert_eq!(waits_for(&second, &[], &[admitted(1, &first), held]), None);
}

#[test]
fn observation_events_keep_standing_hold_and_repair_events_end_it() {
    let (first, second) = (failure("1", &["a"]), failure("2", &["a"]));
    let hold = PrAutoFixSharedRepairHold {
        pr_number: "1".into(),
        failed_head: "head-1b".into(),
        base_branch: "agent-main".into(),
        run_id: "jrun-1".into(),
        leader: pr_auto_fix_leads("T-2", &[admitted(1, &second)])[0]
            .repair
            .clone(),
        checks: first.checks.clone(),
    };
    let held = TaskHistoryEntry::new(at(2), "system", PR_AUTO_FIX_SHARED_REPAIR_EVENT)
        .with_decision(Some(TaskDecision::PrAutoFixSharedRepair(hold.clone())));

    // Non-repair observation and wait events keep the hold standing, so the
    // waiting pull request still leads nothing and never forms a mutual wait.
    for event in [
        PR_AUTO_FIX_READ_DEFERRED_EVENT,
        PR_AUTO_FIX_OUT_OF_RUN_EVENT,
        PR_AUTO_FIX_BASE_RED_EVENT,
    ] {
        let history = vec![
            admitted(1, &first),
            held.clone(),
            TaskHistoryEntry::new(at(3), "system", event),
        ];
        assert!(
            PrAutoFixSharedRepairHold::stands(&history),
            "{event} must not clear a standing hold"
        );
        assert_eq!(
            PrAutoFixSharedRepairHold::latest_standing(&history, "1", "head-1b").as_ref(),
            Some(&hold),
            "{event} must preserve latest_standing"
        );
        assert!(
            pr_auto_fix_leads("T-1", &history).is_empty(),
            "{event} must not re-expose an earlier lead"
        );
        assert_eq!(waits_for(&second, &[], &history), None, "{event}");
    }

    // Actual repair, push, and base update/refresh events end the hold.
    for event in [
        PR_AUTO_FIX_ADMITTED_EVENT,
        PR_AUTO_FIX_PUSHED_EVENT,
        PR_AUTO_FIX_BASE_REFRESH_EVENT,
        PR_BASE_UPDATE_RESERVED_EVENT,
    ] {
        let history = vec![
            admitted(1, &first),
            held.clone(),
            TaskHistoryEntry::new(at(3), "system", event),
        ];
        assert!(
            !PrAutoFixSharedRepairHold::stands(&history),
            "{event} must end a standing hold"
        );
        assert_eq!(
            PrAutoFixSharedRepairHold::latest_standing(&history, "1", "head-1b"),
            None,
            "{event} must clear latest_standing"
        );
        assert_eq!(pr_auto_fix_leads("T-1", &history).len(), 1, "{event}");
    }

    // A later hold on another head does not revive an earlier head's
    // superseded hold.
    let other_head_hold = PrAutoFixSharedRepairHold {
        failed_head: "head-1c".into(),
        ..hold.clone()
    };
    let other_held = TaskHistoryEntry::new(at(4), "system", PR_AUTO_FIX_SHARED_REPAIR_EVENT)
        .with_decision(Some(TaskDecision::PrAutoFixSharedRepair(other_head_hold)));
    let history = vec![
        held,
        TaskHistoryEntry::new(at(3), "system", PR_AUTO_FIX_ADMITTED_EVENT),
        other_held,
    ];
    assert!(PrAutoFixSharedRepairHold::stands(&history));
    assert_eq!(
        PrAutoFixSharedRepairHold::latest_standing(&history, "1", "head-1b"),
        None
    );
    assert!(PrAutoFixSharedRepairHold::latest_standing(&history, "1", "head-1c").is_some());
}

#[test]
fn a_repair_covers_only_the_failures_it_was_handed() {
    let both = failure("1", &["a", "b"]);
    let waits = Some("T-1".to_string());
    assert_eq!(
        waits_for(&failure("2", &["b"]), &[], &[admitted(1, &both)]),
        waits
    );
    assert_eq!(
        waits_for(&both, &[], &[admitted(1, &failure("1", &["a"]))]),
        None,
        "the same pull request is never its own leader"
    );
    assert_eq!(
        waits_for(
            &failure("2", &["a", "b"]),
            &[],
            &[admitted(1, &failure("1", &["a"]))]
        ),
        None,
        "the second failure would be left to nobody"
    );
}

/// A record written before the failure's origin was read leads nothing.
#[test]
fn a_record_without_its_origin_shares_nothing() {
    let legacy: PrAutoFixHeadFailure = serde_json::from_value(json!({
        "pr_number": "1", "failed_head": "head-1", "base_branch": "agent-main",
        "run_id": "jrun-1",
        "checks": [{"check": "CI / test", "step": "Test", "signature": "a"}],
    }))
    .unwrap();
    assert!(pr_auto_fix_leads("T-1", &[admitted(1, &legacy)]).is_empty());
}

#[test]
fn a_leader_has_landed_only_when_its_task_is_done() {
    use PrAutoFixLeadState::{Ended, Landed, Repairing};
    for (task, run, state) in [
        (
            Some(TaskStatus::Review),
            Some(JobRunState::Running),
            Repairing,
        ),
        (Some(TaskStatus::Done), Some(JobRunState::Running), Landed),
        (Some(TaskStatus::Review), Some(JobRunState::Success), Ended),
        (Some(TaskStatus::Review), Some(JobRunState::Held), Ended),
        (
            Some(TaskStatus::Rejected),
            Some(JobRunState::Running),
            Ended,
        ),
        (Some(TaskStatus::Review), None, Ended),
        (None, Some(JobRunState::Running), Ended),
    ] {
        assert_eq!(PrAutoFixLeadState::of(task, run), state, "{task:?} {run:?}");
    }
}
