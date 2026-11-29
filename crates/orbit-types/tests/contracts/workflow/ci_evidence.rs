//! The persisted CI evidence retryable-error entry keeps its wire bytes, and
//! the no-failed-jobs condition reads from the typed gap before the legacy
//! message.

use orbit_types::workflow::{CiErrorGap, CiErrorOperation, CiErrorStage, CiRetryableError};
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
