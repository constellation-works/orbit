use chrono::Utc;
use orbit_types::task::TaskHistoryEntry;
use orbit_types::workflow::{
    ObservedEvidence, POST_HANDOFF_EVIDENCE_FIELD, PostHandoffEvidence, ResidentRight,
    ShortfallAcceptance, UNMET_CRITERIA_HELD_EVENT, UNMET_CRITERIA_MET_BY_PIPELINE_EVENT,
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

const NAMED_TEST: &str = "orbit-web::http_api friction_writes::shared_reads";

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
        {"criterion": 2, "status": "partial", "reason": "x", "owed_to": "merged"}
    ]}))
    .expect("readable");
    assert_eq!(owed[0].owed_to, Some(PostHandoffEvidence::Merged));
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

fn owed_to_base_ci(base_ci: serde_json::Value) -> serde_json::Value {
    json!({"unmet_criteria": [{
        "criterion": 2, "status": "partial", "reason": "x",
        "owed_to": "base_ci", "base_ci": base_ci,
    }]})
}

fn named_tests(tests: &[&str]) -> serde_json::Value {
    json!({"scope": "tests", "platform": "linux", "tests": tests})
}

/// The checks a new handoff meets, as the implement step runs them.
fn check_new(output: &serde_json::Value, criteria: &[&str]) -> Result<Vec<UnmetCriterion>, String> {
    let criteria: Vec<String> = criteria.iter().map(ToString::to_string).collect();
    let unmet = UnmetCriterion::from_output(output)?;
    UnmetCriterion::check_handoff(&unmet, &criteria)?;
    Ok(unmet)
}

#[test]
fn a_base_ci_proof_is_stored_as_given() {
    let criterion = "`friction_writes::shared_reads` passes on the merged commit.";
    for proof in [json!({"scope": "all"}), named_tests(&[NAMED_TEST])] {
        let unmet = check_new(&owed_to_base_ci(proof.clone()), &["other", criterion])
            .unwrap_or_else(|error| panic!("{proof}: {error}"));
        assert_eq!(serde_json::to_value(&unmet[0]).unwrap()["base_ci"], proof);
    }
}

#[test]
fn a_faulty_base_ci_proof_is_refused_with_what_to_correct() {
    let criteria = ["`friction_writes::shared_reads` passes."];
    let mut other_kind = owed_to_base_ci(json!({"scope": "all"}));
    other_kind["unmet_criteria"][0]["owed_to"] = json!("required_checks");
    for (output, says) in [
        (
            owed_to_base_ci(json!(null)),
            "add `\"base_ci\": {\"scope\": \"all\"}",
        ),
        (other_kind, "remove `base_ci` or set `owed_to`"),
        (owed_to_base_ci(named_tests(&[])), "at least one exact"),
        (
            owed_to_base_ci(named_tests(&["friction_writes::shared_reads"])),
            "at least one exact",
        ),
        (
            owed_to_base_ci(json!({"scope": "tests", "platform": "macos", "tests": [NAMED_TEST]})),
            "expected `linux`",
        ),
        (
            owed_to_base_ci(json!({"scope": "tests", "tests": [NAMED_TEST]})),
            "missing field `platform`",
        ),
        (
            owed_to_base_ci(json!({"scope": "all", "tests": [NAMED_TEST]})),
            "unknown field `tests`",
        ),
        (
            owed_to_base_ci(named_tests(&[
                NAMED_TEST,
                "orbit-web::http_api other::test",
            ])),
            "`orbit-web::http_api other::test`, but no acceptance criterion names",
        ),
    ] {
        let error = check_new(&output, &criteria).expect_err(says);
        assert!(error.contains(says), "{says}: {error}");
    }
}

#[test]
fn a_criterion_names_a_test_only_by_its_whole_path() {
    for (criterion, named) in [
        ("run friction_writes::shared_reads.", true),
        ("orbit-web::http_api::friction_writes::shared_reads", true),
        ("orbit-web::http_api friction_writes::shared_reads", true),
        ("friction_writes::shared_reads_twice", false),
        ("friction_writes::shared_reads::inner", false),
        ("old_friction_writes::shared_reads", false),
        ("orbit-cli::cli::friction_writes::shared_reads", false),
        ("shared_reads", false),
    ] {
        let checked = check_new(&owed_to_base_ci(named_tests(&[NAMED_TEST])), &[criterion]);
        assert_eq!(checked.is_ok(), named, "{criterion}: {checked:?}");
    }
}

#[test]
fn a_binary_id_is_matched_whole_before_the_test_path() {
    for (identity, criterion, named) in [
        // A longer binary ID that ends in the identity's binary names another crate.
        (
            NAMED_TEST,
            "orbit-web::http_api::friction_writes::shared_reads",
            true,
        ),
        (
            NAMED_TEST,
            "orbit-web::http_api friction_writes::shared_reads",
            true,
        ),
        (NAMED_TEST, "friction_writes::shared_reads", true),
        (
            NAMED_TEST,
            "other-orbit-web::http_api::friction_writes::shared_reads",
            false,
        ),
        (
            NAMED_TEST,
            "other-orbit-web::http_api friction_writes::shared_reads",
            false,
        ),
        // A different qualified binary ID after a space names another binary, even
        // when the same test path sits under it.
        (
            NAMED_TEST,
            "orbit-cli::cli friction_writes::shared_reads",
            false,
        ),
        (
            NAMED_TEST,
            "orbit-web::other_api friction_writes::shared_reads",
            false,
        ),
        (
            NAMED_TEST,
            "orbit-cli::bin/orbit friction_writes::shared_reads",
            false,
        ),
        (
            "store::contracts migration::roundtrip",
            "store::other migration::roundtrip",
            false,
        ),
        // An earlier test path before the space is not a binary ID.
        (
            NAMED_TEST,
            "friction_writes::shared_writes friction_writes::shared_reads pass on base CI",
            true,
        ),
        (
            NAMED_TEST,
            "orbit-web::http_api friction_writes::shared_writes friction_writes::shared_reads pass",
            true,
        ),
        (
            NAMED_TEST,
            "orbit-web::http_api::friction_writes::shared_writes friction_writes::shared_reads",
            true,
        ),
        (
            NAMED_TEST,
            "After OrbitError::Io. friction_writes::shared_reads passes",
            true,
        ),
        // A module segment that equals a binary name is not a binary ID.
        (
            "cli friction_writes::shared_reads",
            "cli friction_writes::shared_reads",
            true,
        ),
        (
            "cli friction_writes::shared_reads",
            "cli::friction_writes::shared_reads",
            true,
        ),
        (
            "cli friction_writes::shared_reads",
            "orbit-cli::cli::friction_writes::shared_reads",
            false,
        ),
        (
            "cli friction_writes::shared_reads",
            "orbit-cli::cli friction_writes::shared_reads",
            false,
        ),
        ("bar test_x", "bar test_x", true),
        ("bar test_x", "foo::bar::test_x", false),
    ] {
        let output = owed_to_base_ci(named_tests(&[identity]));
        let checked = check_new(&output, &[criterion]);
        assert_eq!(
            checked.is_ok(),
            named,
            "`{criterion}` against `{identity}`: {checked:?}"
        );
    }
}

#[test]
fn a_plain_word_before_the_path_is_prose_unless_it_is_a_binary_id() {
    for (identity, criterion, named) in [
        // An English word that merely ends in the binary's letters names no other binary.
        (
            "store migration::roundtrip",
            "Restore migration::roundtrip passes on base CI",
            true,
        ),
        (
            "run workflow::settle",
            "Rerun workflow::settle passes on base CI",
            true,
        ),
        (
            "test workflow::settle",
            "Run latest workflow::settle passes on base CI",
            true,
        ),
        ("bar test_x", "Verify toolbar test_x passes", true),
        // A word with an empty `::` segment is prose, not a qualified binary ID.
        (
            NAMED_TEST,
            "Run tests:: friction_writes::shared_reads",
            true,
        ),
        // A binary ID with a separator or digit before the binary is another binary.
        (
            "store migration::roundtrip",
            "re-store migration::roundtrip passes",
            false,
        ),
        (
            "store migration::roundtrip",
            "my_store migration::roundtrip passes",
            false,
        ),
        (
            "store migration::roundtrip",
            "v2store migration::roundtrip passes",
            false,
        ),
        (
            "store migration::roundtrip",
            "foo::Restore migration::roundtrip passes",
            false,
        ),
    ] {
        let output = owed_to_base_ci(named_tests(&[identity]));
        let checked = check_new(&output, &[criterion]);
        assert_eq!(
            checked.is_ok(),
            named,
            "`{criterion}` against `{identity}`: {checked:?}"
        );
    }
}

#[test]
fn a_criterion_owed_to_base_ci_holds_whatever_was_observed() {
    // A report stored before the proof was required stays readable.
    for (note, lacks) in [
        (r#""owed_to":"base_ci""#, true),
        (r#""owed_to":"base_ci","base_ci":{"scope":"all"}"#, false),
    ] {
        let note = format!(
            r#"{{"run_id":"r1","criteria":[{{"criterion":2,"status":"partial","reason":"x",{note}}}]}}"#
        );
        let history = [report("system", Some(&note))];
        let current = UnmetCriteriaReport::current(&history)
            .expect("readable")
            .expect("current");
        assert_eq!(current.criteria[0].lacks_base_ci_proof(), lacks);
        assert_eq!(serde_json::to_string(&current).unwrap(), note);
        let green = ObservedEvidence::new(PostHandoffEvidence::BaseCi, "all green");
        let settled = UnmetCriteriaReport::settle(&history, &[green]);
        assert!(settled.met.is_none(), "{settled:?}");
        assert!(settled.hold.is_some(), "{settled:?}");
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
fn a_report_holds_only_once_a_completion_held_the_task_on_it() {
    let held = TaskHistoryEntry::new(Utc::now(), "system", UNMET_CRITERIA_HELD_EVENT)
        .with_note(Some("held".into()));
    let reported_only = vec![report("system", Some(PARTIAL))];
    assert!(!UnmetCriteriaReport::has_completion_hold(&reported_only));
    assert!(
        UnmetCriteriaReport::current_hold(&reported_only)
            .expect("readable")
            .is_none()
    );
    let held_on_it = vec![report("system", Some(PARTIAL)), held.clone()];
    assert!(UnmetCriteriaReport::has_completion_hold(&held_on_it));
    assert!(
        UnmetCriteriaReport::current_hold(&held_on_it)
            .expect("readable")
            .is_some()
    );
    // An unreadable newest report with a following automation hold still counts as held.
    let unreadable_held = vec![report("system", Some("not json")), held.clone()];
    assert!(UnmetCriteriaReport::has_completion_hold(&unreadable_held));
    // A human-authored hold event does not count as an automation hold.
    let human_held = vec![
        report("system", Some(PARTIAL)),
        TaskHistoryEntry::new(Utc::now(), "human:operator", UNMET_CRITERIA_HELD_EVENT)
            .with_note(Some("held".into())),
    ];
    assert!(!UnmetCriteriaReport::has_completion_hold(&human_held));
    // A criterion the pipeline met is no longer held; the rest still are.
    let settled = UnmetCriteriaReport::settle(
        &[report("system", Some(OWED_TO_CHECKS))],
        &[ObservedEvidence::new(
            PostHandoffEvidence::RequiredChecks,
            "checks passed",
        )],
    );
    let met = TaskHistoryEntry::new(Utc::now(), "system", UNMET_CRITERIA_MET_BY_PIPELINE_EVENT)
        .with_note(settled.met.map(|met| met.note()));
    let one_met = vec![report("system", Some(OWED_TO_CHECKS)), met, held.clone()];
    assert_eq!(
        UnmetCriteriaReport::current_hold(&one_met)
            .expect("readable")
            .expect("still held")
            .summary(),
        "criterion 4 partial"
    );
    // A hold on an earlier report does not hold a newer one.
    let newer = vec![held, report("system", Some(PARTIAL))];
    assert!(!UnmetCriteriaReport::has_completion_hold(&newer));
    assert!(
        UnmetCriteriaReport::current_hold(&newer)
            .expect("readable")
            .is_none()
    );
}

#[test]
fn the_hold_reason_leaves_out_criteria_the_pipeline_recorded_met() {
    let settled = UnmetCriteriaReport::settle(
        &[report("system", Some(OWED_TO_CHECKS))],
        &[ObservedEvidence::new(
            PostHandoffEvidence::RequiredChecks,
            "checks passed",
        )],
    );
    let note = settled.met.expect("criterion 3 met").note();
    let met = |by: &str| {
        TaskHistoryEntry::new(Utc::now(), by, UNMET_CRITERIA_MET_BY_PIPELINE_EVENT)
            .with_note(Some(note.clone()))
    };
    // Another criterion is unrecorded: only it is named.
    let reason =
        UnmetCriteriaReport::hold_reason(&[report("system", Some(OWED_TO_CHECKS)), met("system")])
            .expect("criterion 4 still holds");
    assert!(reason.ends_with("criterion 4 partial"), "{reason}");
    // A non-automation met entry is ignored.
    let reason = UnmetCriteriaReport::hold_reason(&[
        report("system", Some(OWED_TO_CHECKS)),
        met("human:operator"),
    ])
    .expect("holds");
    assert!(
        reason.ends_with("criterion 3 partial, criterion 4 partial"),
        "{reason}"
    );
    // A met entry from before the newest report does not count.
    let reason =
        UnmetCriteriaReport::hold_reason(&[met("system"), report("system", Some(OWED_TO_CHECKS))])
            .expect("holds");
    assert!(
        reason.ends_with("criterion 3 partial, criterion 4 partial"),
        "{reason}"
    );
    // Every criterion recorded met: nothing holds.
    let all = TaskHistoryEntry::new(Utc::now(), "system", UNMET_CRITERIA_MET_BY_PIPELINE_EVENT)
        .with_note(Some(
            r#"{"run_id":"r1","criteria":[{"criterion":4,"owed_to":"required_checks","evidence":"ok"}]}"#
                .into(),
        ));
    assert_eq!(
        UnmetCriteriaReport::hold_reason(&[
            report("system", Some(OWED_TO_CHECKS)),
            met("system"),
            all,
        ]),
        None
    );
    // An unreadable newest report still holds.
    assert!(UnmetCriteriaReport::hold_reason(&[report("system", Some("not json"))]).is_some());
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
fn accept_shortfall_and_archive_superseded_close_the_contract_order() {
    assert_eq!(
        ResidentRight::ALL[ResidentRight::ALL.len() - 2..],
        [
            ResidentRight::AcceptShortfall,
            ResidentRight::ArchiveSuperseded
        ]
    );
    assert_eq!(
        ResidentRight::ALL_NAMES[ResidentRight::ALL_NAMES.len() - 2..],
        ["accept_shortfall", "archive_superseded"]
    );
    assert_eq!(
        ResidentRight::parse("accept_shortfall"),
        Some(ResidentRight::AcceptShortfall)
    );
    assert_eq!(
        ResidentRight::parse("archive_superseded"),
        Some(ResidentRight::ArchiveSuperseded)
    );
    assert!(ResidentRight::NAMES.ends_with("auto_task, accept_shortfall or archive_superseded"));
    for (right, name) in ResidentRight::ALL.iter().zip(ResidentRight::ALL_NAMES) {
        assert_eq!(right.as_str(), name);
    }
    assert_eq!(ResidentRight::parse("waive_everything"), None);
}
