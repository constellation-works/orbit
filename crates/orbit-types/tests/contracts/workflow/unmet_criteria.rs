use chrono::Utc;
use orbit_types::task::TaskHistoryEntry;
use orbit_types::workflow::{
    ObservedEvidence, POST_HANDOFF_EVIDENCE_FIELD, PostHandoffEvidence,
    UNMET_CRITERIA_REPORTED_EVENT, UnmetCriteriaReport, UnmetCriterion,
};
use serde_json::json;

const PARTIAL: &str = concat!(
    r#"{"run_id":"r1","criteria":"#,
    r#"[{"criterion":4,"status":"partial","reason":"two hosts unread"}]}"#,
);

const OWED_TO_CHECKS: &str = concat!(
    r#"{"run_id":"r1","criteria":["#,
    r#"{"criterion":3,"status":"partial","reason":"PR checks run after handoff","owed_to":"required_checks"},"#,
    r#"{"criterion":4,"status":"partial","reason":"manual QA not run"}]}"#,
);

fn report(by: &str, note: Option<&str>) -> TaskHistoryEntry {
    TaskHistoryEntry::new(Utc::now(), by, UNMET_CRITERIA_REPORTED_EVENT)
        .with_note(note.map(ToOwned::to_owned))
}

#[test]
fn the_newest_automation_report_is_current_and_an_empty_one_clears_it() {
    let held = vec![report("system", Some(PARTIAL))];
    let current = UnmetCriteriaReport::current(&held)
        .expect("readable")
        .expect("current");
    assert_eq!(current.summary(), "criterion 4 partial");

    let cleared = vec![
        report("system", Some(PARTIAL)),
        report("system", Some(r#"{"run_id":"r2","criteria":[]}"#)),
    ];
    assert!(
        UnmetCriteriaReport::current(&cleared)
            .expect("readable")
            .is_none()
    );
}

#[test]
fn a_report_from_a_non_automation_writer_neither_holds_nor_clears() {
    let history = vec![
        report("system", Some(PARTIAL)),
        report("human:fixture", Some(r#"{"run_id":"r2","criteria":[]}"#)),
    ];
    assert!(
        UnmetCriteriaReport::current(&history)
            .expect("readable")
            .is_some()
    );
    let forged = vec![report("human:fixture", Some(PARTIAL))];
    assert!(
        UnmetCriteriaReport::current(&forged)
            .expect("readable")
            .is_none()
    );
}

#[test]
fn an_unreadable_newest_report_fails_closed() {
    for note in [
        None,
        Some("not json"),
        Some(r#"{"run_id":"r2","criteria":[],"x":1}"#),
    ] {
        let history = vec![
            report("system", Some(r#"{"run_id":"r1","criteria":[]}"#)),
            report("system", note),
        ];
        assert!(UnmetCriteriaReport::current(&history).is_err());
    }
}

#[test]
fn the_output_field_refuses_malformed_lists() {
    assert!(
        UnmetCriterion::from_output(&json!({}))
            .expect("absent")
            .is_empty()
    );
    for bad in [
        json!({"unmet_criteria": [{"criterion": 0, "status": "unmet", "reason": "x"}]}),
        json!({"unmet_criteria": [{"criterion": 1, "status": "unmet", "reason": " "}]}),
        json!({"unmet_criteria": [{"criterion": 1, "status": "done", "reason": "x"}]}),
        json!({"unmet_criteria": [
            {"criterion": 1, "status": "unmet", "reason": "x"},
            {"criterion": 1, "status": "partial", "reason": "y"}
        ]}),
    ] {
        assert!(UnmetCriterion::from_output(&bad).is_err(), "{bad}");
    }
}

#[test]
fn a_partial_may_be_owed_to_post_handoff_evidence_but_an_unmet_one_may_not() {
    let owed = UnmetCriterion::from_output(&json!({"unmet_criteria": [
        {"criterion": 2, "status": "partial", "reason": "x", "owed_to": "base_ci"}
    ]}))
    .expect("readable");
    assert_eq!(owed[0].owed_to, Some(PostHandoffEvidence::BaseCi));
    for bad in [
        json!({"unmet_criteria": [
            {"criterion": 1, "status": "unmet", "reason": "x", "owed_to": "merged"}
        ]}),
        json!({"unmet_criteria": [
            {"criterion": 1, "status": "partial", "reason": "x", "owed_to": "deploy"}
        ]}),
    ] {
        assert!(UnmetCriterion::from_output(&bad).is_err(), "{bad}");
    }
}

#[test]
fn observed_evidence_meets_only_the_partial_owed_to_it() {
    let history = vec![report("system", Some(OWED_TO_CHECKS))];
    let checks = ObservedEvidence::new(PostHandoffEvidence::RequiredChecks, "test passed on abc");

    // Nothing observed: both criteria hold, as before.
    let unobserved = UnmetCriteriaReport::settle(&history, &[]);
    assert!(unobserved.met.is_none());
    assert_eq!(
        unobserved.hold.as_deref(),
        Some(
            "held for review: the implementer of run r1 handed off criterion 3 partial, criterion 4 partial"
        )
    );

    // The checks observed: criterion 3 is met, the unkinded criterion 4 holds.
    let settled = UnmetCriteriaReport::settle(&history, std::slice::from_ref(&checks));
    let met = settled.met.expect("criterion 3 met");
    assert_eq!(met.run_id, "r1");
    assert_eq!(met.criteria.len(), 1);
    assert_eq!(met.criteria[0].criterion, 3);
    assert_eq!(met.criteria[0].evidence, "test passed on abc");
    assert_eq!(
        settled.hold.as_deref(),
        Some("held for review: the implementer of run r1 handed off criterion 4 partial")
    );

    // Evidence of another kind meets nothing.
    let merged = ObservedEvidence::new(PostHandoffEvidence::Merged, "merged");
    assert!(
        UnmetCriteriaReport::settle(&history, &[merged])
            .met
            .is_none()
    );

    // Only owed criteria left: the observed evidence releases the task.
    let only_owed = vec![report(
        "system",
        Some(concat!(
            r#"{"run_id":"r2","criteria":[{"criterion":3,"status":"partial","#,
            r#""reason":"PR checks","owed_to":"required_checks"}]}"#,
        )),
    )];
    let released = UnmetCriteriaReport::settle(&only_owed, &[checks]);
    assert!(released.hold.is_none());
    assert!(released.remaining.is_none());
    assert!(
        released
            .met
            .expect("met")
            .summary()
            .starts_with("criterion 3 met by required_checks")
    );
    assert_eq!(
        UnmetCriteriaReport::current(&only_owed)
            .expect("readable")
            .expect("current")
            .owed_kinds(),
        [PostHandoffEvidence::RequiredChecks]
    );
}

#[test]
fn completion_evidence_carries_the_observed_list_and_anything_else_observes_nothing() {
    let evidence = json!({
        "delivery": {"pr_number": "42"},
        (POST_HANDOFF_EVIDENCE_FIELD): [{"kind": "merged", "detail": "pull request #42 merged"}],
    })
    .to_string();
    assert_eq!(
        ObservedEvidence::from_completion_evidence(&evidence),
        [ObservedEvidence::new(
            PostHandoffEvidence::Merged,
            "pull request #42 merged"
        )]
    );
    for nothing in [
        "not json".to_string(),
        json!({"delivery": {}}).to_string(),
        json!({(POST_HANDOFF_EVIDENCE_FIELD): [{"kind": "deploy", "detail": "x"}]}).to_string(),
    ] {
        assert!(
            ObservedEvidence::from_completion_evidence(&nothing).is_empty(),
            "{nothing}"
        );
    }
}
