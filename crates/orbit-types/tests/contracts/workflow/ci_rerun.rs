//! A `ci_check_rerun_reserved` entry is read the same whether it carries the
//! plan as its typed decision (a one-line note beside it) or, as entries
//! written before [ORB-25127] do, as a serialized-JSON note.

use chrono::{DateTime, Utc};
use orbit_types::task::{TaskDecision, TaskHistoryEntry};
use orbit_types::workflow::{
    CI_RERUN_RESERVED_EVENT, CiInfrastructureRetryPolicy, CiRerunAdmission, CiRerunPlan,
    CiRerunRefusal, CiRerunRoot, decide_ci_rerun_with_policy,
};
use serde_json::json;

fn plan(classification: &str) -> CiRerunPlan {
    CiRerunPlan {
        schema_version: 1,
        repository: "owner/repo".into(),
        repository_id: 7,
        pr_number: "9384".into(),
        head_sha: "a".repeat(40),
        head_branch: "orbit/ORB-1".into(),
        base_branch: "agent-main".into(),
        accepted_base: "b".repeat(40),
        run_id: 43_585_519_019,
        run_attempt: 1,
        workflow_id: 11,
        roots: vec![CiRerunRoot {
            job_id: 100,
            check: "CI / Check / Clippy / Test".into(),
            classification: classification.into(),
            signature: "observed failure".into(),
        }],
        failed_jobs: vec![json!({"id": 100, "completed_at": "2026-11-14T11:50:00Z"})],
        authentication: json!({"run": {"jobs": vec!["x".repeat(64); 64]}, "logs": "y".repeat(4096)}),
    }
}

fn at(ms: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(ms).unwrap()
}

fn legacy_entry(plan: &CiRerunPlan, ms: i64) -> TaskHistoryEntry {
    TaskHistoryEntry::new(at(ms), "system", CI_RERUN_RESERVED_EVENT)
        .with_note(Some(serde_json::to_string(plan).unwrap()))
}

/// The entry as the store persists and reloads it.
fn reloaded(entry: &TaskHistoryEntry) -> TaskHistoryEntry {
    serde_json::from_str(&serde_json::to_string(entry).unwrap()).unwrap()
}

#[test]
fn a_reservation_note_is_one_line_and_the_decision_keeps_the_whole_plan() {
    let plan = plan("unattributed");
    let entry = reloaded(&plan.reservation_entry(at(1_000)));
    let note = entry.note.as_deref().unwrap();
    assert_eq!(
        note,
        "CI rerun reserved: 'CI / Check / Clippy / Test' on PR #9384 run 43585519019 attempt 1 (unattributed)"
    );
    assert_eq!(
        entry.decision,
        Some(TaskDecision::CiRerunReserved(Box::new(plan.clone())))
    );
    assert_eq!(
        CiRerunPlan::from_reservation_entry(&entry),
        Some(plan.clone())
    );

    let mut wide = plan;
    wide.roots = (0..40)
        .map(|job| CiRerunRoot {
            job_id: job,
            check: format!("CI / Test shard {job}\nwith a newline"),
            classification: "flaky".into(),
            signature: String::new(),
        })
        .collect();
    let note = wide.reservation_note();
    assert!(
        !note.contains('\n') && note.chars().count() <= 200,
        "{note}"
    );
}

#[test]
fn admission_decides_the_same_for_a_typed_and_a_legacy_reservation() {
    let policy = CiInfrastructureRetryPolicy::default();
    for classification in ["flaky", "transient", "unattributed"] {
        let reserved = plan(classification);
        let typed = vec![reloaded(&reserved.reservation_entry(at(1_000)))];
        let legacy = vec![reloaded(&legacy_entry(&reserved, 1_000))];
        assert_eq!(
            CiRerunPlan::from_reservation_entry(&typed[0]),
            CiRerunPlan::from_reservation_entry(&legacy[0])
        );
        let mut later = reserved.clone();
        later.run_attempt = 2;
        let mut other_head = reserved.clone();
        other_head.head_sha = "c".repeat(40);
        let mut conflicting = reserved.clone();
        conflicting.authentication = json!({"other": true});
        for candidate in [&reserved, &later, &other_head] {
            for now_ms in [1_000, 10_000_000] {
                let from_typed = decide_ci_rerun_with_policy(&typed, candidate, policy, now_ms);
                let from_legacy = decide_ci_rerun_with_policy(&legacy, candidate, policy, now_ms);
                assert_eq!(from_typed, from_legacy, "{classification} {now_ms}");
            }
        }
        assert_eq!(
            decide_ci_rerun_with_policy(&typed, &reserved, policy, 1_000),
            CiRerunAdmission::Observe(Box::new(reserved.clone()))
        );
        // A typed and a legacy reservation of the same attempt that disagree
        // conflict exactly as two legacy ones do.
        let mixed = vec![
            typed[0].clone(),
            reloaded(&legacy_entry(&conflicting, 2_000)),
        ];
        assert!(matches!(
            decide_ci_rerun_with_policy(&mixed, &reserved, policy, 3_000),
            CiRerunAdmission::Refused(CiRerunRefusal::ConflictingReservations)
        ));
    }
}

#[test]
fn a_foreign_decision_or_unreadable_note_is_no_reservation() {
    let foreign = TaskHistoryEntry::new(at(1_000), "system", CI_RERUN_RESERVED_EVENT)
        .with_note(Some(serde_json::to_string(&plan("flaky")).unwrap()))
        .with_decision(Some(TaskDecision::PilotUnresolved {
            pilot_run_id: "jrun-x".into(),
        }));
    assert_eq!(CiRerunPlan::from_reservation_entry(&foreign), None);
    let unreadable = TaskHistoryEntry::new(at(1_000), "system", CI_RERUN_RESERVED_EVENT)
        .with_note(Some("CI rerun reserved: one line".into()));
    assert_eq!(CiRerunPlan::from_reservation_entry(&unreadable), None);
    assert!(matches!(
        decide_ci_rerun_with_policy(
            &[unreadable],
            &plan("flaky"),
            CiInfrastructureRetryPolicy::default(),
            1_000
        ),
        CiRerunAdmission::Refused(CiRerunRefusal::UnreadableReservation)
    ));
}

#[test]
fn no_edit_repair_requires_matching_ledger_entry_and_shares_head_budget() {
    use orbit_types::workflow::{PR_AUTO_FIX_NO_EDIT_RERUN_EVENT, PrAutoFixNoEditRerun};

    let policy = CiInfrastructureRetryPolicy::default();
    let candidate = plan("no_edit_repair");
    assert_eq!(
        decide_ci_rerun_with_policy(&[], &candidate, policy, 1_000),
        CiRerunAdmission::Refused(CiRerunRefusal::InvalidAuthorization),
        "no_edit_repair without durable no-edit ledger entry is refused"
    );

    let wrong_head = TaskHistoryEntry::new(at(500), "system", PR_AUTO_FIX_NO_EDIT_RERUN_EVENT)
        .with_note(Some(
            serde_json::to_string(&PrAutoFixNoEditRerun {
                pr_number: candidate.pr_number.clone(),
                head_sha: "c".repeat(40),
                run_id: "jrun-1".into(),
                attempt: 1,
            })
            .unwrap(),
        ));
    assert_eq!(
        decide_ci_rerun_with_policy(&[wrong_head], &candidate, policy, 1_000),
        CiRerunAdmission::Refused(CiRerunRefusal::InvalidAuthorization),
        "no_edit_repair requires matching head_sha"
    );

    let unreadable = TaskHistoryEntry::new(at(500), "system", PR_AUTO_FIX_NO_EDIT_RERUN_EVENT)
        .with_note(Some("{".into()));
    let refused = decide_ci_rerun_with_policy(&[unreadable], &candidate, policy, 1_000);
    assert_eq!(
        refused,
        CiRerunAdmission::Refused(CiRerunRefusal::UnreadableNoEditRepair { at: at(500) }),
        "an unreadable no-edit entry is not a missing one"
    );

    let matching = TaskHistoryEntry::new(at(500), "system", PR_AUTO_FIX_NO_EDIT_RERUN_EVENT)
        .with_note(Some(
            serde_json::to_string(&PrAutoFixNoEditRerun {
                pr_number: candidate.pr_number.clone(),
                head_sha: candidate.head_sha.clone(),
                run_id: "jrun-1".into(),
                attempt: 1,
            })
            .unwrap(),
        ));

    let mut mixed = candidate.clone();
    mixed.roots.push(CiRerunRoot {
        job_id: 101,
        check: "CI / Extra".into(),
        classification: "flaky".into(),
        signature: "observed failure".into(),
    });
    assert_eq!(
        decide_ci_rerun_with_policy(std::slice::from_ref(&matching), &mixed, policy, 1_000),
        CiRerunAdmission::Refused(CiRerunRefusal::InvalidAuthorization),
        "no_edit_repair roots cannot mix classifications"
    );

    assert_eq!(
        decide_ci_rerun_with_policy(std::slice::from_ref(&matching), &candidate, policy, 1_000),
        CiRerunAdmission::Reserved,
        "matching no-edit repair reserves one rerun"
    );

    let reserved = reloaded(&candidate.reservation_entry(at(1_000)));
    let mut later_attempt = candidate.clone();
    later_attempt.run_attempt = 2;
    assert_eq!(
        decide_ci_rerun_with_policy(&[matching, reserved], &later_attempt, policy, 2_000),
        CiRerunAdmission::Observe(Box::new(candidate)),
        "repeat failure observes the spent reservation instead of issuing a second rerun"
    );
}

#[test]
fn second_send_availability_fails_closed_after_claim_or_unreadable_history() {
    use orbit_types::workflow::{
        CI_CHECK_RERUN_EVENT, CI_CHECK_RERUN_SECOND_SEND_EVENT, CI_CHECK_RERUN_SEND_FAILED_EVENT,
        CiCheckRerunEvent, CiCheckRerunRecord, CiCheckRerunSendFailedRecord,
        ci_rerun_second_send_available, ci_rerun_second_send_note,
    };

    let candidate = plan("transient");
    let first_failure = reloaded(
        &TaskHistoryEntry::new(at(1_000), "system", CI_CHECK_RERUN_SEND_FAILED_EVENT).with_note(
            Some(
                CiCheckRerunSendFailedRecord {
                    head: Some(candidate.head_sha.clone()),
                    pr_number: candidate.pr_number.parse().ok(),
                    run_id: Some(candidate.run_id),
                    run_attempt: Some(candidate.run_attempt),
                    attempt: Some(1),
                    failed_at_ms: Some(1_000),
                    error: Some("lost reply".into()),
                }
                .to_history_note()
                .unwrap(),
            ),
        ),
    );
    assert!(!ci_rerun_second_send_available(&[], &candidate));
    assert!(ci_rerun_second_send_available(
        std::slice::from_ref(&first_failure),
        &candidate
    ));

    let marker = reloaded(
        &TaskHistoryEntry::new(at(2_000), "system", CI_CHECK_RERUN_SECOND_SEND_EVENT)
            .with_note(Some(ci_rerun_second_send_note(&candidate).unwrap())),
    );
    assert!(!ci_rerun_second_send_available(
        &[first_failure.clone(), marker],
        &candidate
    ));

    let unreadable_marker =
        TaskHistoryEntry::new(at(2_000), "system", CI_CHECK_RERUN_SECOND_SEND_EVENT)
            .with_note(Some("{".into()));
    assert!(!ci_rerun_second_send_available(
        &[first_failure.clone(), unreadable_marker],
        &candidate
    ));

    let incomplete_marker =
        TaskHistoryEntry::new(at(2_000), "system", CI_CHECK_RERUN_SECOND_SEND_EVENT).with_note(
            Some(
                CiCheckRerunSendFailedRecord {
                    head: Some(candidate.head_sha.clone()),
                    pr_number: candidate.pr_number.parse().ok(),
                    run_id: Some(candidate.run_id),
                    run_attempt: None,
                    attempt: Some(2),
                    ..Default::default()
                }
                .to_history_note()
                .unwrap(),
            ),
        );
    assert!(!ci_rerun_second_send_available(
        &[first_failure.clone(), incomplete_marker],
        &candidate
    ));

    let answered =
        TaskHistoryEntry::new(at(2_000), "system", CI_CHECK_RERUN_EVENT).with_note(Some(
            CiCheckRerunRecord {
                head: Some(candidate.head_sha.clone()),
                pr_number: candidate.pr_number.parse().ok(),
                run_id: Some(candidate.run_id),
                event: Some(CiCheckRerunEvent::PullRequest),
                jobs: Vec::new(),
                legacy_pull_requests: Vec::new(),
            }
            .to_history_note()
            .unwrap(),
        ));
    assert!(!ci_rerun_second_send_available(
        &[first_failure.clone(), answered],
        &candidate
    ));

    assert!(!ci_rerun_second_send_available(
        &[first_failure.clone(), first_failure.clone()],
        &candidate
    ));

    let mut other_attempt = candidate.clone();
    other_attempt.run_attempt = 2;
    let other_marker = TaskHistoryEntry::new(at(2_000), "system", CI_CHECK_RERUN_SECOND_SEND_EVENT)
        .with_note(Some(ci_rerun_second_send_note(&other_attempt).unwrap()));
    assert!(ci_rerun_second_send_available(
        &[first_failure, other_marker],
        &candidate
    ));
}
