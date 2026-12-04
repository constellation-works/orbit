//! The persisted CI evidence retryable-error entry keeps its wire bytes, and
//! the no-failed-jobs condition reads from the typed gap before the legacy
//! message.

use orbit_types::workflow::{
    BoundCiDiagnosticUnit, CiErrorGap, CiErrorOperation, CiErrorStage, CiFailureRegionByteRange,
    CiRetryableError, CiStepAttribution, DecodedCiDiagnosticUnit, MAX_BOUND_FAILURE_REGIONS_BYTES,
    MAX_BOUND_RUNNER_COMMAND_BYTES,
};
use serde_json::{Value, json};

#[test]
fn persisted_entry_round_trips_byte_identical_with_unknown_literals() {
    let wire = json!({
        "stage": "discovery", "operation": "future_read", "run_id": "41",
        "job_id": null, "retryable": true, "message": "m",
    });
    let error: CiRetryableError = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(
        error.operation,
        CiErrorOperation::Other("future_read".into())
    );
    assert_eq!(error.job_id, Some(Value::Null));
    assert_eq!(serde_json::to_string(&error).unwrap(), wire.to_string());
}

#[test]
fn no_failed_jobs_reads_the_typed_gap_before_the_legacy_message() {
    let reworded = CiRetryableError::new(
        CiErrorStage::Registration,
        CiErrorOperation::RunView,
        "reworded",
    );
    assert!(
        reworded
            .clone()
            .with_gap(CiErrorGap::NoFailedJobs)
            .is_no_failed_jobs()
    );
    assert!(!reworded.is_no_failed_jobs());
    let legacy = CiRetryableError::new(
        CiErrorStage::Registration,
        CiErrorOperation::RunView,
        "failed run returned no failed jobs",
    );
    assert!(legacy.is_no_failed_jobs());
    assert!(
        !legacy
            .with_gap(CiErrorGap::Other("other".into()))
            .is_no_failed_jobs()
    );
}

#[test]
fn bound_runner_command_round_trips_byte_identical_with_optional_fields() {
    let text = "##[group]Run cargo test\n##[endgroup]\nerror: test failed\n";
    let named = BoundCiDiagnosticUnit::runner_command(42, "Test", text).unwrap();
    let expected_named = json!({
        "kind": "runner_command",
        "complete": true,
        "text": text,
        "returned_bytes": text.len(),
        "job_id": 42,
        "step": "Test",
    });
    assert_eq!(
        serde_json::to_string(&named).unwrap(),
        expected_named.to_string()
    );
    assert_eq!(
        BoundCiDiagnosticUnit::decode_snapshot(Some(&expected_named)),
        DecodedCiDiagnosticUnit::Bound(named.clone())
    );

    let unattributed = named.with_step_attribution(CiStepAttribution::Unattributed);
    let expected_unattributed = json!({
        "kind": "runner_command",
        "complete": true,
        "text": text,
        "returned_bytes": text.len(),
        "step_attribution": "unattributed",
        "job_id": 42,
        "step": "Test",
    });
    assert_eq!(
        serde_json::to_string(&unattributed).unwrap(),
        expected_unattributed.to_string()
    );
    assert_eq!(
        serde_json::from_value::<BoundCiDiagnosticUnit>(expected_unattributed).unwrap(),
        unattributed
    );

    // Hand-built fixtures may omit `returned_bytes` on `runner_command`.
    let without_len = json!({
        "kind": "runner_command",
        "complete": true,
        "job_id": 42,
        "step": "Test",
        "text": text,
    });
    let DecodedCiDiagnosticUnit::Bound(BoundCiDiagnosticUnit::RunnerCommand(decoded)) =
        BoundCiDiagnosticUnit::decode_snapshot(Some(&without_len))
    else {
        panic!("expected valid runner_command without returned_bytes");
    };
    assert_eq!(decoded.returned_bytes, None);
    assert_eq!(decoded.text, text);
}

#[test]
fn bound_failure_regions_round_trip_wire_order_and_reject_contradictions() {
    let text =
        "FAIL [ 0.1s] suite failing_test\n[... output block cut; 12 bytes not retained ...]\n";
    let raw = json!({
        "kind": "runner_failure_regions",
        "complete": false,
        "command_complete": true,
        "selection_complete": true,
        "text": text,
        "returned_bytes": text.len(),
        "command_bytes": 1000,
        "retained_source_bytes": 250,
        "omitted_bytes": 750,
        "assertion_payload_omitted_bytes": 50,
        "failure_anchor_count": 2,
        "byte_ranges": [{
            "start_byte": 100,
            "end_byte": 362,
            "retained_source_bytes": 250,
            "omitted_bytes": 12,
        }],
    });
    let unit = BoundCiDiagnosticUnit::from_raw_failure_regions(&raw, 99, "Tests")
        .unwrap()
        .with_step_attribution(CiStepAttribution::Unattributed);
    let regions = unit.as_failure_regions().unwrap();
    assert!(regions.has_cut_block());
    assert_eq!(
        regions.byte_ranges,
        Some(vec![CiFailureRegionByteRange {
            start_byte: 100,
            end_byte: 362,
            retained_source_bytes: 250,
            omitted_bytes: 12,
        }])
    );
    let mut expected = raw.clone();
    expected["step_attribution"] = json!("unattributed");
    expected["job_id"] = json!(99);
    expected["step"] = json!("Tests");
    assert_eq!(serde_json::to_string(&unit).unwrap(), expected.to_string());
    assert_eq!(
        BoundCiDiagnosticUnit::decode_snapshot(Some(&expected)),
        DecodedCiDiagnosticUnit::Bound(unit)
    );

    assert_eq!(
        BoundCiDiagnosticUnit::decode_snapshot(None),
        DecodedCiDiagnosticUnit::Absent
    );
    assert_eq!(
        BoundCiDiagnosticUnit::decode_snapshot(Some(&Value::Null)),
        DecodedCiDiagnosticUnit::Absent
    );

    // Every failure-region refusal stays `InvalidFailureRegions`, distinct from
    // `Absent` and non-region `Invalid`.
    for (label, mutate) in [
        (
            "complete=true",
            Box::new(|v: &mut Value| v["complete"] = json!(true)) as Box<dyn Fn(&mut Value)>,
        ),
        (
            "command_complete=false",
            Box::new(|v| v["command_complete"] = json!(false)),
        ),
        (
            "selection_complete=false",
            Box::new(|v| v["selection_complete"] = json!(false)),
        ),
        (
            "sum mismatch",
            Box::new(|v| v["command_bytes"] = json!(999)),
        ),
        (
            "zero retained",
            Box::new(|v| {
                v["retained_source_bytes"] = json!(0);
                v["omitted_bytes"] = json!(1000);
            }),
        ),
        (
            "zero omitted",
            Box::new(|v| {
                v["retained_source_bytes"] = json!(1000);
                v["omitted_bytes"] = json!(0);
            }),
        ),
        (
            "assertions exceed omitted",
            Box::new(|v| v["assertion_payload_omitted_bytes"] = json!(751)),
        ),
        (
            "zero anchors",
            Box::new(|v| v["failure_anchor_count"] = json!(0)),
        ),
        (
            "returned_bytes mismatch",
            Box::new(|v| v["returned_bytes"] = json!(1)),
        ),
        (
            "oversized text",
            Box::new(|v| {
                let big = "x".repeat(MAX_BOUND_FAILURE_REGIONS_BYTES + 1);
                v["returned_bytes"] = json!(big.len());
                v["text"] = json!(big);
            }),
        ),
        (
            "missing job_id",
            Box::new(|v| {
                v.as_object_mut().unwrap().remove("job_id");
            }),
        ),
        ("blank step", Box::new(|v| v["step"] = json!("   "))),
    ] {
        let mut malformed = expected.clone();
        mutate(&mut malformed);
        let decoded = BoundCiDiagnosticUnit::decode_snapshot(Some(&malformed));
        assert_eq!(
            decoded,
            DecodedCiDiagnosticUnit::InvalidFailureRegions,
            "case {label} must stay InvalidFailureRegions"
        );
        assert!(decoded.is_failure_regions(), "case {label}");
        assert!(
            serde_json::from_value::<BoundCiDiagnosticUnit>(malformed).is_err(),
            "case {label} must fail typed deserialization"
        );
    }

    let incomplete_cmd = json!({
        "kind": "runner_command", "complete": false, "job_id": 42, "step": "Test", "text": "err",
    });
    assert_eq!(
        BoundCiDiagnosticUnit::decode_snapshot(Some(&incomplete_cmd)),
        DecodedCiDiagnosticUnit::Invalid
    );
    assert!(
        BoundCiDiagnosticUnit::runner_command(
            42,
            "Test",
            "x".repeat(MAX_BOUND_RUNNER_COMMAND_BYTES + 1)
        )
        .is_none()
    );
}

#[test]
fn inconclusive_cancellation_rule_classifies_jobs_and_runs() {
    use orbit_types::workflow::{
        CONCURRENCY_CANCELLATION_FIELD, is_inconclusive_cancellation, job_concurrency_cancellation,
        job_is_inconclusive_cancellation,
    };

    let step = json!(["build"]);
    let no_steps = json!({"conclusion": "cancelled", "failed_steps": []});
    let missing_steps = json!({"conclusion": "cancelled"});
    let non_array_steps = json!({"conclusion": "cancelled", "failed_steps": "build"});
    let real_failure = json!({"conclusion": "cancelled", "failed_steps": step});
    let concurrency = json!({
        "conclusion": "cancelled", "failed_steps": step,
        CONCURRENCY_CANCELLATION_FIELD: "superseded",
    });
    let string_only = json!({"conclusion": "cancelled", "failed_steps": step,
        CONCURRENCY_CANCELLATION_FIELD: 7});
    let failed = json!({"conclusion": "failure", "failed_steps": []});

    assert!(job_is_inconclusive_cancellation(&no_steps));
    assert!(job_is_inconclusive_cancellation(&missing_steps));
    assert!(job_is_inconclusive_cancellation(&non_array_steps));
    assert!(job_is_inconclusive_cancellation(&concurrency));
    assert!(!job_is_inconclusive_cancellation(&real_failure));
    assert!(!job_is_inconclusive_cancellation(&string_only));
    assert!(!job_is_inconclusive_cancellation(&failed));
    assert_eq!(
        job_concurrency_cancellation(&concurrency),
        Some("superseded")
    );
    assert_eq!(job_concurrency_cancellation(&string_only), None);

    assert!(is_inconclusive_cancellation(
        &json!({"evidence_state": "inconclusive"})
    ));
    assert!(is_inconclusive_cancellation(
        &json!({"failed_jobs": [no_steps, concurrency]})
    ));
    assert!(!is_inconclusive_cancellation(
        &json!({"failed_jobs": [no_steps, real_failure], "conclusion": "cancelled",
            "investigated": true})
    ));
    for failed_jobs in [json!([]), Value::Null] {
        let investigated = json!({"failed_jobs": failed_jobs, "conclusion": "cancelled",
            "investigated": true});
        let uninvestigated = json!({"failed_jobs": failed_jobs, "conclusion": "cancelled"});
        assert!(is_inconclusive_cancellation(&investigated));
        assert!(!is_inconclusive_cancellation(&uninvestigated));
    }
}
