//! [ORB-10002] Job run state machine tests for the `interrupted` state.

use orbit_types::workflow::{JobRunState, RunEvent};

#[test]
fn interrupted_is_terminal_and_rejects_further_events() {
    assert!(JobRunState::Interrupted.is_terminal());
    for event in [
        RunEvent::Start,
        RunEvent::Complete,
        RunEvent::Fail,
        RunEvent::Timeout,
        RunEvent::Cancel,
        RunEvent::Abandon,
        RunEvent::Interrupt,
    ] {
        assert!(
            JobRunState::Interrupted.try_transition(event).is_err(),
            "interrupted must reject {event}"
        );
    }
}

/// [ORB-10965] Owner identity — pid paired with its start-time token — is the
/// equivalence key for a duplicate Start. A reused pid is not the same owner.
#[test]
fn run_owner_equivalence_pairs_pid_with_its_start_time_token() {
    use chrono::Utc;

    use orbit_types::workflow::JobRun;

    let now = Utc::now();
    let mut run = JobRun {
        build: None,
        executed_on: None,
        run_id: "jrun-owner".to_string(),
        job_id: "job-owner".to_string(),
        attempt: 1,
        state: JobRunState::Running,
        scheduled_at: now,
        started_at: Some(now),
        finished_at: None,
        duration_ms: None,
        created_at: now,
        pid: Some(4242),
        pid_start_time: Some("v1:99".to_string()),
        input: None,
        retry_source_run_id: None,
        knowledge_metrics: None,
        resolved_crew: None,
        crew_model: None,
        steps: Vec::new(),
    };

    let legacy = serde_json::to_value(&run).expect("legacy shape");
    assert!(legacy.get("executed_on").is_none());
    let loaded: JobRun = serde_json::from_value(legacy).expect("legacy run");
    assert_eq!(loaded.executed_on, None);
    assert!(run.is_owned_by(4242, Some("v1:99")));
    assert!(
        !run.is_owned_by(4242, Some("v1:100")),
        "a reused pid with a different start time is a different process"
    );
    assert!(!run.is_owned_by(4243, Some("v1:99")));

    // A host that cannot produce a start-time token still compares by pid.
    run.pid_start_time = None;
    assert!(run.is_owned_by(4242, None));
    assert!(!run.is_owned_by(4242, Some("v1:99")));
}

#[test]
fn persisted_retrying_runs_can_be_cancelled_or_interrupted() {
    let state: JobRunState = serde_json::from_str("\"retrying\"").unwrap();
    assert!(!state.is_terminal());
    for (event, expected) in [
        (RunEvent::Cancel, JobRunState::Cancelled),
        (RunEvent::Interrupt, JobRunState::Interrupted),
    ] {
        let next = state
            .try_transition(event)
            .expect("a sleeping retry must remain recoverable");
        assert_eq!(next, expected);
        assert!(next.is_terminal());
    }
}

#[test]
fn skipped_runs_are_terminal_and_reject_further_events() {
    assert!(JobRunState::Skipped.is_terminal());
    for event in [
        RunEvent::Start,
        RunEvent::Complete,
        RunEvent::Fail,
        RunEvent::Timeout,
        RunEvent::Cancel,
        RunEvent::Abandon,
        RunEvent::Interrupt,
        RunEvent::Hold,
    ] {
        assert!(JobRunState::Skipped.try_transition(event).is_err());
    }
}

/// A stored step as its JSON record carries it, with `error_code` and
/// `failure_code` as given and the runner's canary-miss diagnostic.
fn canary_step(extra: serde_json::Value) -> orbit_types::workflow::JobRunStep {
    let mut step = serde_json::json!({
        "step_index": 0,
        "target_type": "activity",
        "target_id": "implement",
        "started_at": null,
        "finished_at": null,
        "duration_ms": null,
        "exit_code": null,
        "agent_response_json": null,
        "state": "failed",
        "error_code": null,
        "error_message": "[image_not_seen] provider `codex` finished without returning the canary \
                          code in `result.canary` (it returned none)",
    });
    if let (Some(step), Some(extra)) = (step.as_object_mut(), extra.as_object()) {
        step.extend(extra.clone());
    }
    serde_json::from_value(step).unwrap()
}

#[test]
fn verified_canary_miss_round_trips_as_image_not_seen() {
    use orbit_types::workflow::StepFailureCode;

    let step = canary_step(serde_json::json!({
        "error_code": "image_not_seen",
        "failure_code": "image_not_seen",
    }));
    assert_eq!(step.failure_code, Some(StepFailureCode::ImageNotSeen));
    let wire = serde_json::to_value(&step).unwrap();
    assert_eq!(wire["failure_code"], "image_not_seen");
    let reread: orbit_types::workflow::JobRunStep = serde_json::from_value(wire).unwrap();
    assert_eq!(reread, step);
    assert_eq!(
        StepFailureCode::parse("image_not_seen"),
        StepFailureCode::ImageNotSeen
    );
    assert_eq!(StepFailureCode::ImageNotSeen.as_str(), "image_not_seen");
    assert_eq!(
        reread.failure_code_with_legacy_markers(),
        Some(StepFailureCode::ImageNotSeen)
    );
}

#[test]
fn legacy_marker_only_step_reads_as_image_not_seen_and_coded_steps_keep_their_code() {
    use orbit_types::workflow::StepFailureCode;

    let legacy = canary_step(serde_json::json!({}));
    assert_eq!(legacy.failure_code, None);
    assert_eq!(legacy.typed_failure_code(), None);
    assert_eq!(
        legacy.failure_code_with_legacy_markers(),
        Some(StepFailureCode::ImageNotSeen),
        "a code-less record keeps its historical canary diagnosis"
    );

    let unrelated = canary_step(serde_json::json!({
        "error_code": "AGENT_INVOCATION_FAILED",
        "error_message": "agent exited 1",
    }));
    assert_eq!(
        unrelated.failure_code_with_legacy_markers(),
        Some(StepFailureCode::Other(
            "AGENT_INVOCATION_FAILED".to_string()
        ))
    );

    let neutralized = canary_step(serde_json::json!({
        "error_message": orbit_types::workflow::neutralize_control_plane_markers(
            "child said [image_not_seen]"
        ),
    }));
    assert_eq!(neutralized.failure_code_with_legacy_markers(), None);
}

#[test]
fn inspection_crew_unavailable_is_typed_and_legacy_rows_still_classify() {
    use orbit_types::workflow::{
        INSPECTION_CREW_UNAVAILABLE_ERROR_CODE, StepFailureCode, is_inspection_crew_unavailable,
    };

    assert_eq!(
        StepFailureCode::parse(INSPECTION_CREW_UNAVAILABLE_ERROR_CODE),
        StepFailureCode::InspectionCrewUnavailable
    );
    assert_eq!(
        StepFailureCode::from(INSPECTION_CREW_UNAVAILABLE_ERROR_CODE.to_string()),
        StepFailureCode::InspectionCrewUnavailable
    );
    assert_eq!(
        serde_json::to_value(StepFailureCode::InspectionCrewUnavailable).unwrap(),
        "inspection_crew_unavailable"
    );

    // A typed code decides alone, whatever the message says.
    assert!(is_inspection_crew_unavailable(
        Some("inspection_crew_unavailable"),
        Some("job validation failed: no crew can inspect"),
    ));
    assert!(is_inspection_crew_unavailable(
        Some("inspection_crew_unavailable"),
        None
    ));

    // Old-shape rows: no code, or the generic code, with the token only in
    // the message.
    let legacy = "job executor: invalid input: inspection_crew_unavailable: no crew can inspect";
    assert!(is_inspection_crew_unavailable(None, Some(legacy)));
    assert!(is_inspection_crew_unavailable(
        Some("pipeline_step_failed"),
        Some(legacy)
    ));
    assert!(!is_inspection_crew_unavailable(
        None,
        Some("agent exited 1")
    ));
    assert!(!is_inspection_crew_unavailable(None, None));

    // Any other code names its own failure; the message token is not read.
    assert!(!is_inspection_crew_unavailable(
        Some("invalid_response"),
        Some(legacy)
    ));
}
