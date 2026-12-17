use chrono::{DateTime, Utc};
use orbit_types::task::{TaskDecision, TaskHistoryEntry};
use orbit_types::workflow::{
    OwedCriterion, POST_DEPLOY_OWED_EVENT, POST_DEPLOY_RECORDED_EVENT, PostDeployOutcome,
    PostDeployOwed, PostDeployRecord, PostDeployResult,
};
use serde_json::json;

fn owed_criterion(criterion: usize, host: &str) -> OwedCriterion {
    OwedCriterion {
        criterion,
        host: host.into(),
        command: "orbit-latency --samples 20 /api/readiness".into(),
        target: "p95 <= 150 ms".into(),
        candidate_evidence: "one store read".into(),
    }
}

fn fixed_time(rfc3339: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(rfc3339)
        .unwrap()
        .with_timezone(&Utc)
}

#[test]
fn newest_unreadable_owed_declaration_never_resurrects_an_older_record() {
    let old = TaskHistoryEntry::new(Utc::now(), "system", POST_DEPLOY_OWED_EVENT)
        .with_note(Some(r#"{"run_id":"old","criteria":[]}"#.into()));
    for note in [
        None,
        Some("not json".into()),
        Some(r#"{"run_id":"new","criteria":[],"future":true}"#.into()),
    ] {
        let history = vec![
            old.clone(),
            TaskHistoryEntry::new(Utc::now(), "system", POST_DEPLOY_OWED_EVENT).with_note(note),
        ];
        assert!(
            PostDeployRecord::read(&history).is_err(),
            "unreadable newest must not expose the old all-met record"
        );
    }

    // A mismatched typed decision beside a valid note and an invalid typed
    // payload must also fail closed without reviving the older record.
    let valid_note = Some(r#"{"run_id":"new","criteria":[]}"#.to_string());
    let mismatched = TaskHistoryEntry::new(Utc::now(), "system", POST_DEPLOY_OWED_EVENT)
        .with_note(valid_note.clone())
        .with_decision(Some(TaskDecision::DrainApprovalHeld {
            classification: "other".into(),
        }));
    assert!(
        PostDeployRecord::read(&[old.clone(), mismatched]).is_err(),
        "mismatched decision must not fall back to its note or revive an older declaration"
    );

    let invalid_typed = TaskHistoryEntry::new(Utc::now(), "system", POST_DEPLOY_OWED_EVENT)
        .with_note(valid_note)
        .with_decision(Some(TaskDecision::PostDeployOwed(PostDeployOwed {
            run_id: "new".into(),
            criteria: vec![owed_criterion(0, "deploy-host")],
        })));
    assert!(
        PostDeployRecord::read(&[old, invalid_typed]).is_err(),
        "invalid typed PostDeployOwed must fail closed without falling back to its note"
    );
}

#[test]
fn a_newest_owed_declaration_from_a_non_automation_actor_is_refused() {
    let owed = PostDeployOwed {
        run_id: "delivery".into(),
        criteria: vec![],
    };
    let note = Some(serde_json::to_string(&owed).unwrap());
    let legacy_history = vec![
        TaskHistoryEntry::new(Utc::now(), "system", POST_DEPLOY_OWED_EVENT).with_note(note.clone()),
        TaskHistoryEntry::new(Utc::now(), "human:fixture", POST_DEPLOY_OWED_EVENT)
            .with_note(note.clone()),
    ];
    assert!(
        PostDeployRecord::read(&legacy_history).is_err(),
        "a legacy operator declaration may not replace the owner's owed declaration"
    );

    let typed_history = vec![
        TaskHistoryEntry::new(Utc::now(), "system", POST_DEPLOY_OWED_EVENT)
            .with_note(note.clone())
            .with_decision(Some(TaskDecision::PostDeployOwed(owed.clone()))),
        TaskHistoryEntry::new(Utc::now(), "human:fixture", POST_DEPLOY_OWED_EVENT)
            .with_note(note)
            .with_decision(Some(TaskDecision::PostDeployOwed(owed))),
    ];
    assert!(
        PostDeployRecord::read(&typed_history).is_err(),
        "a typed operator declaration may not replace the owner's owed declaration"
    );
}

#[test]
fn pre_change_note_only_fixture_matches_typed_events_and_wire_diff_is_decision_only() {
    let t1 = fixed_time("2026-12-10T10:00:00Z");
    let t2 = fixed_time("2026-12-10T10:05:00Z");
    let t3 = fixed_time("2026-12-10T10:10:00Z");

    let owed = PostDeployOwed {
        run_id: "jrun-pre-change".into(),
        criteria: vec![owed_criterion(2, "dk-server-2")],
    };
    let failed = PostDeployResult {
        criterion: 2,
        outcome: PostDeployOutcome::Failed,
        evidence: "p95 was 188 ms".into(),
    };
    let met = PostDeployResult {
        criterion: 2,
        outcome: PostDeployOutcome::Met,
        evidence: "p95 was 119 ms".into(),
    };

    let owed_note = serde_json::to_string(&owed).unwrap();
    let failed_note = serde_json::to_string(&failed).unwrap();
    let met_note = serde_json::to_string(&met).unwrap();

    // Pre-change note-only raw JSON fixtures without any `decision` field.
    let legacy_owed_json = json!({
        "at": t1,
        "by": "system",
        "event": POST_DEPLOY_OWED_EVENT,
        "note": owed_note,
    });
    let legacy_failed_json = json!({
        "at": t2,
        "by": "human:operator",
        "event": POST_DEPLOY_RECORDED_EVENT,
        "note": failed_note,
    });
    let legacy_met_json = json!({
        "at": t3,
        "by": "human:operator",
        "event": POST_DEPLOY_RECORDED_EVENT,
        "note": met_note,
    });

    let legacy_owed: TaskHistoryEntry = serde_json::from_value(legacy_owed_json.clone()).unwrap();
    let legacy_failed: TaskHistoryEntry =
        serde_json::from_value(legacy_failed_json.clone()).unwrap();
    let legacy_met: TaskHistoryEntry = serde_json::from_value(legacy_met_json.clone()).unwrap();
    assert!(legacy_owed.decision.is_none());
    assert!(legacy_failed.decision.is_none());
    assert!(legacy_met.decision.is_none());

    let typed_owed = legacy_owed
        .clone()
        .with_decision(Some(TaskDecision::PostDeployOwed(owed.clone())));
    let typed_failed = legacy_failed
        .clone()
        .with_decision(Some(TaskDecision::PostDeployResult(failed.clone())));
    let typed_met = legacy_met
        .clone()
        .with_decision(Some(TaskDecision::PostDeployResult(met.clone())));

    // Only the named `decision` field changes on disk/wire.
    for (legacy_json, typed_entry, expected_kind) in [
        (&legacy_owed_json, &typed_owed, "post_deploy_owed"),
        (&legacy_failed_json, &typed_failed, "post_deploy_result"),
        (&legacy_met_json, &typed_met, "post_deploy_result"),
    ] {
        let mut typed_json = serde_json::to_value(typed_entry).unwrap();
        let decision = typed_json.as_object_mut().unwrap().remove("decision");
        assert_eq!(decision.as_ref().unwrap()["kind"], expected_kind);
        assert_eq!(
            &typed_json, legacy_json,
            "raw history JSON must differ only by the new typed decision"
        );
    }

    // Every lifecycle stage yields the exact same PostDeployRecord and outstanding set.
    for (legacy, typed, expected_outstanding) in [
        (vec![legacy_owed.clone()], vec![typed_owed.clone()], vec![2]),
        (
            vec![legacy_owed.clone(), legacy_failed.clone()],
            vec![typed_owed.clone(), typed_failed.clone()],
            vec![2],
        ),
        (
            vec![legacy_owed, legacy_failed, legacy_met],
            vec![typed_owed, typed_failed, typed_met],
            vec![],
        ),
    ] {
        let legacy_record = PostDeployRecord::read(&legacy).unwrap().unwrap();
        let typed_record = PostDeployRecord::read(&typed).unwrap().unwrap();
        assert_eq!(legacy_record, typed_record);
        assert_eq!(legacy_record.outstanding(), expected_outstanding);
        assert_eq!(typed_record.outstanding(), expected_outstanding);
    }
}

#[test]
fn conflicting_note_cannot_override_typed_record_and_mismatched_result_is_ignored() {
    let typed_owed = PostDeployOwed {
        run_id: "jrun-typed".into(),
        criteria: vec![owed_criterion(2, "deploy-host")],
    };
    let conflicting_owed_note = serde_json::to_string(&PostDeployOwed {
        run_id: "jrun-conflicting".into(),
        criteria: vec![],
    })
    .unwrap();
    let owed_entry = TaskHistoryEntry::new(Utc::now(), "system", POST_DEPLOY_OWED_EVENT)
        .with_note(Some(conflicting_owed_note))
        .with_decision(Some(TaskDecision::PostDeployOwed(typed_owed.clone())));

    // Typed failed result with a conflicting `met` note keeps criterion 2 owed.
    let met_note = serde_json::to_string(&PostDeployResult {
        criterion: 2,
        outcome: PostDeployOutcome::Met,
        evidence: "conflicting note says met".into(),
    })
    .unwrap();
    let typed_failed = PostDeployResult {
        criterion: 2,
        outcome: PostDeployOutcome::Failed,
        evidence: "typed decision says failed".into(),
    };
    let failed_entry =
        TaskHistoryEntry::new(Utc::now(), "human:operator", POST_DEPLOY_RECORDED_EVENT)
            .with_note(Some(met_note.clone()))
            .with_decision(Some(TaskDecision::PostDeployResult(typed_failed.clone())));

    let record = PostDeployRecord::read(&[owed_entry.clone(), failed_entry])
        .unwrap()
        .unwrap();
    assert_eq!(record.owed, typed_owed);
    assert_eq!(record.outstanding(), vec![2]);
    assert_eq!(record.recorded[0].as_ref().unwrap().result, typed_failed);

    // Mismatched decision variant beside a valid `met` note cannot satisfy the obligation.
    let mismatched_result =
        TaskHistoryEntry::new(Utc::now(), "human:operator", POST_DEPLOY_RECORDED_EVENT)
            .with_note(Some(met_note))
            .with_decision(Some(TaskDecision::DrainApprovalHeld {
                classification: "other".into(),
            }));
    let record = PostDeployRecord::read(&[owed_entry.clone(), mismatched_result])
        .unwrap()
        .unwrap();
    assert_eq!(record.outstanding(), vec![2]);
    assert!(record.recorded[0].is_none());

    // Typed met result with a conflicting `failed` note clears criterion 2.
    let failed_note = serde_json::to_string(&typed_failed).unwrap();
    let typed_met = PostDeployResult {
        criterion: 2,
        outcome: PostDeployOutcome::Met,
        evidence: "typed decision says met".into(),
    };
    let met_entry = TaskHistoryEntry::new(Utc::now(), "human:operator", POST_DEPLOY_RECORDED_EVENT)
        .with_note(Some(failed_note))
        .with_decision(Some(TaskDecision::PostDeployResult(typed_met.clone())));

    let record = PostDeployRecord::read(&[owed_entry, met_entry])
        .unwrap()
        .unwrap();
    assert!(record.outstanding().is_empty());
    assert_eq!(record.recorded[0].as_ref().unwrap().result, typed_met);
}

#[test]
fn automated_and_prior_measurements_are_ignored_and_unknown_decision_fields_are_rejected() {
    let owed = PostDeployOwed {
        run_id: "jrun-current".into(),
        criteria: vec![owed_criterion(2, "deploy-host")],
    };
    let met = PostDeployResult {
        criterion: 2,
        outcome: PostDeployOutcome::Met,
        evidence: "p95 was 110 ms".into(),
    };
    let prior_human_met =
        TaskHistoryEntry::new(Utc::now(), "human:operator", POST_DEPLOY_RECORDED_EVENT)
            .with_note(Some(serde_json::to_string(&met).unwrap()))
            .with_decision(Some(TaskDecision::PostDeployResult(met.clone())));
    let current_owed = TaskHistoryEntry::new(Utc::now(), "system", POST_DEPLOY_OWED_EVENT)
        .with_note(Some(serde_json::to_string(&owed).unwrap()))
        .with_decision(Some(TaskDecision::PostDeployOwed(owed)));
    let automated_met = TaskHistoryEntry::new(Utc::now(), "system", POST_DEPLOY_RECORDED_EVENT)
        .with_note(Some(serde_json::to_string(&met).unwrap()))
        .with_decision(Some(TaskDecision::PostDeployResult(met.clone())));

    let record = PostDeployRecord::read(&[prior_human_met, current_owed.clone(), automated_met])
        .unwrap()
        .unwrap();
    assert_eq!(
        record.outstanding(),
        vec![2],
        "measurements before the declaration or by automation must be ignored"
    );
    assert!(record.recorded[0].is_none());

    let later_human_met =
        TaskHistoryEntry::new(Utc::now(), "human:operator", POST_DEPLOY_RECORDED_EVENT)
            .with_note(Some(serde_json::to_string(&met).unwrap()))
            .with_decision(Some(TaskDecision::PostDeployResult(met)));
    let record = PostDeployRecord::read(&[current_owed, later_human_met])
        .unwrap()
        .unwrap();
    assert!(record.outstanding().is_empty());

    // `deny_unknown_fields` on both payloads still applies inside `TaskDecision`.
    assert!(
        serde_json::from_value::<TaskDecision>(json!({
            "kind": "post_deploy_owed",
            "run_id": "jrun-1",
            "criteria": [],
            "future": true,
        }))
        .is_err()
    );
    assert!(
        serde_json::from_value::<TaskDecision>(json!({
            "kind": "post_deploy_result",
            "criterion": 2,
            "outcome": "met",
            "evidence": "ok",
            "future": true,
        }))
        .is_err()
    );
}
