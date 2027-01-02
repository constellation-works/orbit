#![allow(missing_docs)]

fn setup_failure(before_admission: bool) -> orbit_engine::DispatchError {
    orbit_engine::DispatchError::WorktreeSetupFailed {
        action: "worktree_setup".into(),
        message: "unusable branch name".into(),
        before_admission,
        unreadable_task_id: None,
        payload_fault: None,
    }
}

#[test]
fn dispatch_error_retryability_classification_table() {
    // ORB-10006: retryable-vs-permanent classification consumed by the step
    // retry wrapper. Permanent (non-retryable) errors fail fast; transient
    // ones burn retry attempts.
    use orbit_engine::DispatchError;

    let permanent: Vec<DispatchError> = vec![
        DispatchError::ToolDenied {
            tool_name: "fs.write".into(),
            iteration: 1,
        },
        DispatchError::DeterministicActionNotRegistered("nope".into()),
        DispatchError::JobValidation("bad".into()),
        DispatchError::InspectionCrewUnavailable("no crew can inspect".into()),
        DispatchError::RetryConfigInvalid {
            step_id: "s".into(),
            field: "max_attempts",
            value: 0,
            invariant: "max_attempts >= 1".into(),
        },
        DispatchError::HostRequired("host"),
        DispatchError::CliInvocationPermanent("agent config: bad model".into()),
        DispatchError::WorktreeIntegrity {
            code: "worktree_escape",
            diagnostic: r#"{"task_id":"ORB-1"}"#.into(),
        },
        DispatchError::RecoverableVcsConflict(Box::new(orbit_common::RecoverableVcsConflict {
            operation: "git_rebase".into(),
            original_base_sha: "base-before".into(),
            target_base_sha: "base-target".into(),
            conflicting_paths: vec!["src/lib.rs".into()],
            conflicting_files: Vec::new(),
            diagnostic: "stopped on unmerged index entries".into(),
        })),
        DispatchError::TaskCompletionLiveRun {
            task_id: "T1".into(),
            run_id: "jrun-live".into(),
        },
        DispatchError::DeterministicActionRefused {
            action: "review_gate_settle".into(),
            message: "review_gate_blocked: verdict reject".into(),
        },
        setup_failure(true),
    ];
    for err in &permanent {
        assert!(err.is_non_retryable(), "expected non-retryable: {err:?}");
    }

    let transient: Vec<DispatchError> = vec![
        DispatchError::CliInvocationFailed("spawn claude: EAGAIN".into()),
        DispatchError::DeterministicActionFailed {
            action: "a".into(),
            message: "flaky".into(),
        },
        DispatchError::JobExecution("executor hiccup".into()),
        DispatchError::AuditFailed("sink".into()),
        setup_failure(false),
    ];
    for err in &transient {
        assert!(!err.is_non_retryable(), "expected retryable: {err:?}");
    }
}

#[test]
fn inspection_crew_unavailable_carries_its_typed_code_and_reads_as_job_validation() {
    use orbit_engine::DispatchError;
    use orbit_types::workflow::{INSPECTION_CREW_UNAVAILABLE_ERROR_CODE, StepFailureCode};

    let message = "activity crew drawn from `workflow.purpose_crews.task_pilot` cannot be \
                   resolved or used: invalid input: inspection_crew_unavailable: no crew can inspect";
    let typed = DispatchError::InspectionCrewUnavailable(message.into());
    let untyped = DispatchError::JobValidation(message.into());

    assert_eq!(typed.to_string(), untyped.to_string());
    assert_eq!(typed.failure_code(), INSPECTION_CREW_UNAVAILABLE_ERROR_CODE);
    assert_eq!(
        typed.step_failure_code(),
        Some(StepFailureCode::InspectionCrewUnavailable)
    );
    assert_eq!(untyped.failure_code(), "pipeline_step_failed");
    assert_eq!(untyped.step_failure_code(), None);
    let crossed = orbit_engine::dispatch_error_to_orbit(typed);
    assert_eq!(
        crossed.to_string(),
        orbit_engine::dispatch_error_to_orbit(untyped).to_string()
    );
}
