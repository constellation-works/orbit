use chrono::Utc;
use orbit_types::task::TaskHistoryEntry;
use orbit_types::workflow::{UNMET_CRITERIA_REPORTED_EVENT, UnmetCriteriaReport, UnmetCriterion};
use serde_json::json;

const PARTIAL: &str = concat!(
    r#"{"run_id":"r1","criteria":"#,
    r#"[{"criterion":4,"status":"partial","reason":"two hosts unread"}]}"#,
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
