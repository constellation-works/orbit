use chrono::Utc;
use orbit_types::task::TaskHistoryEntry;
use orbit_types::workflow::{
    ResidentRight, ShortfallAcceptance, UNMET_CRITERIA_HELD_EVENT, UNMET_CRITERIA_REPORTED_EVENT,
    UnmetCriteriaReport, UnmetCriterion,
};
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

#[test]
fn a_report_holds_only_once_a_completion_held_the_task_on_it() {
    let held = TaskHistoryEntry::new(Utc::now(), "system", UNMET_CRITERIA_HELD_EVENT)
        .with_note(Some("held".into()));
    let reported_only = vec![report("system", Some(PARTIAL))];
    assert!(
        UnmetCriteriaReport::current_hold(&reported_only)
            .expect("readable")
            .is_none()
    );
    let held_on_it = vec![report("system", Some(PARTIAL)), held.clone()];
    assert!(
        UnmetCriteriaReport::current_hold(&held_on_it)
            .expect("readable")
            .is_some()
    );
    // A hold on an earlier report does not hold a newer one.
    let newer = vec![held, report("system", Some(PARTIAL))];
    assert!(
        UnmetCriteriaReport::current_hold(&newer)
            .expect("readable")
            .is_none()
    );
}

#[test]
fn shortfall_acceptances_must_cover_exactly_the_held_partial_criteria() {
    let report = |criteria: serde_json::Value| -> UnmetCriteriaReport {
        serde_json::from_value(json!({"run_id": "r1", "criteria": criteria})).unwrap()
    };
    let partial = report(json!([
        {"criterion": 1, "status": "partial", "reason": "x"},
        {"criterion": 3, "status": "partial", "reason": "y"},
    ]));
    let accept = |value: serde_json::Value| ShortfallAcceptance::from_input(&value).unwrap();
    let both = accept(json!([
        {"criterion": 1, "reason": "ok", "follow_up": "ORB-9"},
        {"criterion": 3, "reason": "ok", "follow_up": "none", "follow_up_reason": "gone"},
    ]));
    ShortfallAcceptance::check_against(&partial, &both).expect("covers every held criterion");
    assert_eq!(both[0].follow_up_task(), Some("ORB-9"));
    assert_eq!(both[1].follow_up_task(), None);

    for (acceptances, refusal) in [
        (
            json!([{"criterion": 1, "reason": "ok", "follow_up": "ORB-9"}]),
            "held criterion 3 has no acceptance reason",
        ),
        (
            json!([
                {"criterion": 1, "reason": "ok", "follow_up": "ORB-9"},
                {"criterion": 3, "reason": "ok", "follow_up": "ORB-9"},
                {"criterion": 2, "reason": "ok", "follow_up": "ORB-9"},
            ]),
            "criterion 2 is not held",
        ),
        (
            json!([
                {"criterion": 1, "reason": " ", "follow_up": "ORB-9"},
                {"criterion": 3, "reason": "ok", "follow_up": "ORB-9"},
            ]),
            "criterion 1 needs a non-empty `reason`",
        ),
        (
            json!([
                {"criterion": 1, "reason": "ok", "follow_up": "none"},
                {"criterion": 3, "reason": "ok", "follow_up": "ORB-9"},
            ]),
            "criterion 1 needs a non-empty `follow_up_reason`",
        ),
        (
            json!([
                {"criterion": 1, "reason": "ok", "follow_up": ""},
                {"criterion": 3, "reason": "ok", "follow_up": "ORB-9"},
            ]),
            "criterion 1 needs a `follow_up` task ID or `none`",
        ),
        (
            json!([
                {"criterion": 1, "reason": "ok", "follow_up": "ORB-9"},
                {"criterion": 1, "reason": "ok", "follow_up": "ORB-9"},
            ]),
            "criterion 1 is accepted twice",
        ),
    ] {
        let error =
            ShortfallAcceptance::check_against(&partial, &accept(acceptances)).expect_err(refusal);
        assert!(error.contains(refusal), "{refusal}: {error}");
    }

    let unmet = report(json!([{"criterion": 2, "status": "unmet", "reason": "x"}]));
    let error = ShortfallAcceptance::check_against(
        &unmet,
        &accept(json!([{"criterion": 2, "reason": "ok", "follow_up": "ORB-9"}])),
    )
    .expect_err("an unmet criterion stays with the operator");
    assert!(
        error.contains("criterion 2 is held unmet, not partial"),
        "{error}"
    );
    assert!(ShortfallAcceptance::from_input(&json!([{"criterion": 1, "reason": "ok"}])).is_err());
}

#[test]
fn accept_shortfall_is_the_last_right_in_contract_order() {
    assert_eq!(
        ResidentRight::ALL.last(),
        Some(&ResidentRight::AcceptShortfall)
    );
    assert_eq!(ResidentRight::ALL_NAMES.last(), Some(&"accept_shortfall"));
    assert_eq!(
        ResidentRight::parse("accept_shortfall"),
        Some(ResidentRight::AcceptShortfall)
    );
    assert!(ResidentRight::NAMES.ends_with("auto_task or accept_shortfall"));
    for (right, name) in ResidentRight::ALL.iter().zip(ResidentRight::ALL_NAMES) {
        assert_eq!(right.as_str(), name);
    }
    assert_eq!(ResidentRight::parse("waive_everything"), None);
}
