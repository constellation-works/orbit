//! Deterministic final-summary faults at the shared crate-private finalizer
//! (unit admission criterion 2). Targeting this seam keeps worker checkpoint
//! writes available and exercises unsuccessful outcomes without a provider.
//! The same seam finalizes a claimed leaf, which the boundary executes only
//! under an owner-bound worker binding it refuses to fabricate (criterion 3).

use chrono::Utc;
use orbit_types::record::OrbitEvent;
use orbit_types::workflow::automation::SourceRevision;
use orbit_types::workflow::{
    JobRun, JobRunState, JobRunTrigger, PipelineState, ReviewEvidenceHold, ReviewEvidenceKind,
    ReviewEvidenceRequirement, TaskCancellationPolicy,
};
use serde_json::{Value, json};

use crate::app;
use crate::app::audit::audit_failure_incidents;
use crate::app::run::finalize_v2_pipeline_run;
use crate::app::run::get_job_run_backend;
use crate::app::run::pipeline::{
    V2JobRunResult, V2RunFinalizationOptions, record_delivered_worktree_cleanup,
};
use crate::app::run::plan_job_run_resume;
use crate::app::run::seed_v2_pipeline_run;
use crate::app::run::write_run_state;
use crate::app::run::{job_run_to_json, run_display_steps};
use crate::runtime::Run;

#[derive(Clone, Copy, Debug)]
enum SummaryFault {
    State,
    Diagnostic,
}

#[test]
fn held_and_unsuccessful_runs_finalize_despite_summary_store_faults() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &held_and_unsuccessful_runs_finalize_despite_summary_store_faults,
    )) {
        return;
    }
    for options in [
        V2RunFinalizationOptions::DIRECT,
        V2RunFinalizationOptions::DETACHED_WORKER,
    ] {
        for final_state in [JobRunState::Held, JobRunState::Failed] {
            for fault in [SummaryFault::State, SummaryFault::Diagnostic] {
                let root = tempfile::tempdir().unwrap();
                let global = root.path().join("global");
                let workspace = root.path().join("repo/.orbit");
                std::fs::create_dir_all(&global).unwrap();
                std::fs::create_dir_all(&workspace).unwrap();
                let runtime = crate::composition::from_roots(&global, &workspace).unwrap();
                let started = Utc::now();
                let input = json!({});
                let run = runtime
                    .stored()
                    .stores()
                    .jobs()
                    .insert_job_run(
                        "finalization_fixture",
                        1,
                        started,
                        Some(input.clone()),
                        None,
                    )
                    .unwrap();
                runtime
                    .stored()
                    .stores()
                    .jobs()
                    .mark_job_run_running(&run.run_id, started, std::process::id())
                    .unwrap();
                let seeded =
                    PipelineState::new(run.run_id.clone(), run.job_id.clone(), input.clone());
                write_run_state(runtime.stored(), &run.run_id, &seeded).unwrap();
                let held = final_state == JobRunState::Held;
                let hold = held.then(|| ReviewEvidenceHold {
                    schema_version: 1,
                    attempt_id: "fixture-attempt".into(),
                    lineage_key: "fixture-lineage".into(),
                    run_id: run.run_id.clone(),
                    candidate: SourceRevision {
                        commit: "fixture-commit".into(),
                        tree: "fixture-tree".into(),
                    },
                    task_meaning_digest: "fixture-meaning".into(),
                    task_spec_digest: None,
                    requirements: vec![ReviewEvidenceRequirement {
                        kind: ReviewEvidenceKind::NativeOs,
                        name: "Native fixture check".into(),
                        command: "native fixture".into(),
                        artifact: "evidence/native.json".into(),
                        os: None,
                        hosted_check: None,
                    }],
                    published_ref: None,
                    candidate_carry: None,
                });
                let message = "candidate validation failed with its original cause";
                let pipeline = if held {
                    json!({"inspect": {"gate": "awaiting_evidence", "evidence_hold": hold}})
                } else {
                    json!({"inspect": {"message": message}})
                };
                let result = V2JobRunResult {
                    run_id: run.run_id.clone(),
                    job_name: run.job_id.clone(),
                    success: false,
                    evidence_hold: hold,
                    forge_hold: None,
                    child_cancelled: false,
                    pipeline,
                    message: (!held).then(|| message.into()),
                    failure_code: None,
                    events_emitted: 0,
                    parked: None,
                };
                let database = orbit_config::resolved_audit_db_path(
                    &orbit_common::Env::capture(),
                    &orbit_config::ConfigRoots::new(&global, &workspace),
                )
                .unwrap();
                let connection = rusqlite::Connection::open(database).unwrap();
                // Run state lives in its own table, so the terminal write on
                // `job_runs` is unaffected. Reject only the summary change.
                connection
                    .execute_batch(match fault {
                        SummaryFault::State => {
                            "CREATE TRIGGER fail_summary BEFORE UPDATE OF pipeline_state_json \
                             ON job_run_states \
                             WHEN NEW.pipeline_state_json IS NOT OLD.pipeline_state_json \
                             BEGIN SELECT RAISE(ABORT, 'injected state failure'); END;"
                        }
                        SummaryFault::Diagnostic => {
                            "CREATE TRIGGER fail_summary BEFORE INSERT ON job_run_steps \
                             BEGIN SELECT RAISE(ABORT, 'injected diagnostic failure'); END;"
                        }
                    })
                    .unwrap();
                let log_path = root.path().join("warnings.jsonl");
                let log = std::fs::File::create(&log_path).unwrap();
                let subscriber = tracing_subscriber::fmt()
                    .json()
                    .without_time()
                    .with_max_level(tracing::Level::WARN)
                    .with_writer(move || log.try_clone().unwrap())
                    .finish();
                tracing::subscriber::with_default(subscriber, || {
                    finalize_v2_pipeline_run(
                        &runtime,
                        &run,
                        &input,
                        started,
                        Utc::now(),
                        Ok(&result),
                        options,
                    )
                })
                .expect("ORB-14525: a summary fault must not escape before terminal finalization");

                let stored = get_job_run_backend(runtime.stored(), &run.run_id)
                    .unwrap()
                    .unwrap();
                assert_eq!(stored.state, final_state, "{options:?}, {fault:?}");
                assert!(stored.finished_at.is_some());
                match fault {
                    SummaryFault::State => {
                        assert_eq!(
                            app::run::read_run_state(runtime.stored(), &run.run_id)
                                .unwrap()
                                .unwrap(),
                            seeded
                        );
                        assert_eq!(stored.steps.len(), 1);
                        assert_eq!(stored.steps[0].state, final_state);
                        if held {
                            assert_eq!(
                                stored.steps[0].error_code.as_deref(),
                                Some("review_awaiting_evidence")
                            );
                            assert!(
                                stored.steps[0]
                                    .error_message
                                    .as_ref()
                                    .is_some_and(|detail| !detail.is_empty())
                            );
                        } else {
                            assert_eq!(stored.steps[0].error_message.as_deref(), Some(message));
                        }
                    }
                    SummaryFault::Diagnostic => {
                        assert!(stored.steps.is_empty(), "the diagnostic fault must fire");
                        assert_eq!(
                            app::run::read_run_state(runtime.stored(), &run.run_id)
                                .unwrap()
                                .unwrap()
                                .pipeline,
                            result.pipeline
                        );
                    }
                }
                let (operation, error) = match (held, fault) {
                    (true, SummaryFault::State) => {
                        ("persist held run state", "injected state failure")
                    }
                    (false, SummaryFault::State) => {
                        ("persist failed run state", "injected state failure")
                    }
                    (true, SummaryFault::Diagnostic) => {
                        ("record held step", "injected diagnostic failure")
                    }
                    (false, SummaryFault::Diagnostic) => {
                        ("record failure step", "injected diagnostic failure")
                    }
                };
                let events: Vec<Value> = std::fs::read_to_string(&log_path)
                    .unwrap()
                    .lines()
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect();
                assert!(
                    events.iter().any(|event| {
                        event["level"] == "WARN"
                            && event["target"] == "orbit.core.job_run"
                            && event["fields"]["run_id"] == run.run_id
                            && event["fields"]["operation"] == operation
                            && event["fields"]["error"]
                                .as_str()
                                .is_some_and(|detail| detail.contains(error))
                    }),
                    "the rejected summary must emit a warning correlated with its run: {events:?}"
                );
            }
        }
    }
}

/// [ORB-15517] A claimed leaf its provider's usage limit stopped holds on
/// the provider and its reset, through either finalization branch, and
/// records the deferral Incidents lists. Owner-local provider holds have
/// public-worker coverage in the runtime integration tests. Targets the
/// finalizer because only an owner-bound worker can execute a claimed leaf,
/// which no crate-root fixture can stand up.
#[test]
fn a_claimed_leaf_provider_limit_holds_and_records_a_deferral() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &a_claimed_leaf_provider_limit_holds_and_records_a_deferral,
    )) {
        return;
    }
    let limit = "step `implement` failed: [provider_limit] provider=codex \
                 resets_at=2026-10-09T22:42:00Z cli subprocess exited with code 1: You've hit \
                 your usage limit.";
    for job in ["task_claimed_local_pipeline", "task_claimed_pr_pipeline"] {
        for as_error in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let global = root.path().join("global");
            let workspace = root.path().join("repo/.orbit");
            std::fs::create_dir_all(&global).unwrap();
            std::fs::create_dir_all(&workspace).unwrap();
            let runtime = crate::composition::from_roots(&global, &workspace).unwrap();
            let started = Utc::now();
            let input = json!({});
            let run = runtime
                .stored()
                .stores()
                .jobs()
                .insert_job_run(job, 1, started, Some(input.clone()), None)
                .unwrap();
            runtime
                .stored()
                .stores()
                .jobs()
                .mark_job_run_running(&run.run_id, started, std::process::id())
                .unwrap();
            let seeded = PipelineState::new(run.run_id.clone(), run.job_id.clone(), input.clone());
            write_run_state(runtime.stored(), &run.run_id, &seeded).unwrap();
            let result = V2JobRunResult {
                run_id: run.run_id.clone(),
                job_name: run.job_id.clone(),
                success: false,
                evidence_hold: None,
                forge_hold: None,
                child_cancelled: false,
                pipeline: json!({}),
                message: Some(limit.into()),
                failure_code: None,
                events_emitted: 0,
                parked: None,
            };
            let error = crate::OrbitError::Execution(limit.into());
            let outcome = if as_error { Err(&error) } else { Ok(&result) };
            finalize_v2_pipeline_run(
                &runtime,
                &run,
                &input,
                started,
                Utc::now(),
                outcome,
                V2RunFinalizationOptions::DETACHED_WORKER,
            )
            .unwrap();

            let stored = get_job_run_backend(runtime.stored(), &run.run_id)
                .unwrap()
                .unwrap();
            let case = format!("{job}, as_error={as_error}: {:?}", stored.steps);
            let deferred = audit_failure_incidents(
                runtime.stored(),
                &orbit_store::contract::FailureIncidentQuery::default(),
            )
            .unwrap()
            .incidents
            .into_iter()
            .filter(|incident| {
                incident.surface == orbit_store::contract::RUN_DEFERRED_SURFACE
                    && incident.run_ids.contains(&run.run_id)
            })
            .map(|incident| incident.class)
            .collect::<Vec<_>>();
            assert_eq!(stored.state, JobRunState::Held, "{case}");
            let step = stored.steps.last().expect("held diagnostic step");
            assert_eq!(step.error_code.as_deref(), Some("provider_limit"), "{case}");
            let text = step.error_message.as_deref().unwrap_or_default();
            assert!(
                text.contains("`codex`") && text.contains("2026-10-09T22:42:00Z"),
                "the hold names the provider and its reset: {case}"
            );
            assert_eq!(
                orbit_types::workflow::failed_provider(text),
                Some("codex"),
                "claim settlement still reads the provider: {case}"
            );
            assert_eq!(
                deferred,
                [orbit_store::contract::FailureClass::Deferred],
                "{case}"
            );
        }
    }
}

#[test]
fn code_only_hold_is_audited_held_and_finalizes_held() {
    use orbit_common::RemoteToolCode;
    use orbit_engine::JobOutcome;
    use orbit_types::workflow::StepFailureCode;

    use crate::app::run::pipeline::audit_terminal_outcome;

    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &code_only_hold_is_audited_held_and_finalizes_held,
    )) {
        return;
    }
    let message = "the operator has not recorded approval";
    let outcome = JobOutcome {
        success: false,
        evidence_hold: None,
        forge_hold: None,
        child_cancelled: false,
        pipeline: json!({}),
        message: Some(message.into()),
        failure_code: Some(StepFailureCode::OwnerSignoffRequired),
        audit_failures: 0,
        degraded_audit: false,
        telemetry_failures: 0,
        degraded_telemetry: false,
        parked: None,
    };
    let (label, _) = audit_terminal_outcome("task_pr_pipeline", &Ok(outcome));
    assert_eq!(label, "held", "a typed hold code is audited held");

    let error = crate::OrbitError::RemoteTool {
        code: RemoteToolCode::Other("baseline_red".into()),
        message: "required validation failed on this candidate".into(),
        payload: json!({}),
    };
    let (label, _) = audit_terminal_outcome("task_pr_pipeline", &Err(error));
    assert_eq!(label, "held", "a typed error code is audited held");

    let root = tempfile::tempdir().unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = crate::composition::from_roots(&global, &workspace).unwrap();
    let started = Utc::now();
    let input = json!({});
    let run = runtime
        .stored()
        .stores()
        .jobs()
        .insert_job_run("task_pr_pipeline", 1, started, Some(input.clone()), None)
        .unwrap();
    runtime
        .stored()
        .stores()
        .jobs()
        .mark_job_run_running(&run.run_id, started, std::process::id())
        .unwrap();
    write_run_state(
        runtime.stored(),
        &run.run_id,
        &PipelineState::new(run.run_id.clone(), run.job_id.clone(), input.clone()),
    )
    .unwrap();
    let result = V2JobRunResult {
        run_id: run.run_id.clone(),
        job_name: run.job_id.clone(),
        success: false,
        evidence_hold: None,
        forge_hold: None,
        child_cancelled: false,
        pipeline: json!({}),
        message: Some(message.into()),
        failure_code: Some(StepFailureCode::OwnerSignoffRequired),
        events_emitted: 0,
        parked: None,
    };
    finalize_v2_pipeline_run(
        &runtime,
        &run,
        &input,
        started,
        Utc::now(),
        Ok(&result),
        V2RunFinalizationOptions::DETACHED_WORKER,
    )
    .unwrap();
    let stored = get_job_run_backend(runtime.stored(), &run.run_id)
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, JobRunState::Held);
}

#[test]
fn detached_worker_persists_unrecognized_audit_step_outcomes_as_failed() {
    use orbit_engine::V2AuditWriter;
    use orbit_types::workflow::activity_job::V2AuditEventKind;

    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &detached_worker_persists_unrecognized_audit_step_outcomes_as_failed,
    )) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = crate::composition::from_roots(&global, &workspace).unwrap();
    let started = Utc::now();
    let input = json!({});
    let run = runtime
        .stored()
        .stores()
        .jobs()
        .insert_job_run("task_pr_pipeline", 1, started, Some(input.clone()), None)
        .unwrap();
    runtime
        .stored()
        .stores()
        .jobs()
        .mark_job_run_running(&run.run_id, started, std::process::id())
        .unwrap();
    write_run_state(
        runtime.stored(),
        &run.run_id,
        &PipelineState::new(run.run_id.clone(), run.job_id.clone(), input.clone()),
    )
    .unwrap();
    let writer = V2AuditWriter::with_disk_sinks(
        &runtime.base().paths().audit_dir,
        runtime.stored().stores().host_store().clone(),
        runtime.base().workspace_id().unwrap(),
        &run.run_id,
        "fixture",
        Some(runtime.base().paths().repo_root.as_path()),
    )
    .unwrap();
    let emit = |kind| writer.emit(kind).unwrap();
    emit(V2AuditEventKind::StepStarted {
        step_id: "implement".into(),
    });
    emit(V2AuditEventKind::StepFinished {
        step_id: "implement".into(),
        lock_wait_ms: None,
        outcome: "not-a-state".into(),
        error_code: Some("image_not_seen".into()),
        error_diagnostic: None,
        error_message: Some("the picture was not read".into()),
    });
    emit(V2AuditEventKind::StepStarted {
        step_id: "check".into(),
    });
    emit(V2AuditEventKind::StepFinished {
        step_id: "check".into(),
        lock_wait_ms: None,
        outcome: "finished".into(),
        error_code: None,
        error_diagnostic: None,
        error_message: None,
    });
    emit(V2AuditEventKind::StepStarted {
        step_id: "hanging".into(),
    });
    let result = V2JobRunResult {
        run_id: run.run_id.clone(),
        job_name: run.job_id.clone(),
        success: true,
        evidence_hold: None,
        forge_hold: None,
        child_cancelled: false,
        pipeline: json!({}),
        message: None,
        failure_code: None,
        events_emitted: 0,
        parked: None,
    };
    finalize_v2_pipeline_run(
        &runtime,
        &run,
        &input,
        started,
        Utc::now(),
        Ok(&result),
        V2RunFinalizationOptions::DETACHED_WORKER,
    )
    .unwrap();
    let stored = get_job_run_backend(runtime.stored(), &run.run_id)
        .unwrap()
        .unwrap();
    let state_of = |id: &str| {
        stored
            .steps
            .iter()
            .find(|step| step.target_id == id)
            .unwrap_or_else(|| panic!("missing step {id}: {:?}", stored.steps))
            .state
    };
    assert_eq!(state_of("implement"), JobRunState::Failed);
    assert_eq!(state_of("check"), JobRunState::Success);
    assert_eq!(state_of("hanging"), JobRunState::Failed);
    // The stored step says why in words; the run that succeeded past it
    // still records no failure of its own.
    let row = job_run_to_json(&stored, None);
    let step = row["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|step| step["target_id"] == "implement")
        .unwrap();
    assert_eq!(step["error_code"], "image_not_seen");
    assert_eq!(
        step["error_sentence"],
        "The agent did not see the picture it was given"
    );
    for field in ["error_code", "error_sentence", "error_message"] {
        assert_eq!(row[field], json!(null), "{field}");
    }
}

/// [ORB-42024] A step that failed with a typed code and is later skipped or
/// denied in the same run (a `when:` guard gone false after a recovery
/// rewind, or a denied retry) must not keep the prior attempt's code or
/// diagnostic: the closing event replaces the outcome and message, so it
/// replaces the code too.
#[test]
fn skipped_and_denied_steps_drop_a_prior_attempts_error_code() {
    use orbit_engine::V2AuditWriter;
    use orbit_types::workflow::activity_job::V2AuditEventKind;

    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &skipped_and_denied_steps_drop_a_prior_attempts_error_code,
    )) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = crate::composition::from_roots(&global, &workspace).unwrap();
    let started = Utc::now();
    let input = json!({});
    let run = runtime
        .stored()
        .stores()
        .jobs()
        .insert_job_run("task_pr_pipeline", 1, started, Some(input.clone()), None)
        .unwrap();
    runtime
        .stored()
        .stores()
        .jobs()
        .mark_job_run_running(&run.run_id, started, std::process::id())
        .unwrap();
    write_run_state(
        runtime.stored(),
        &run.run_id,
        &PipelineState::new(run.run_id.clone(), run.job_id.clone(), input.clone()),
    )
    .unwrap();
    let writer = V2AuditWriter::with_disk_sinks(
        &runtime.base().paths().audit_dir,
        runtime.stored().stores().host_store().clone(),
        runtime.base().workspace_id().unwrap(),
        &run.run_id,
        "fixture",
        Some(runtime.base().paths().repo_root.as_path()),
    )
    .unwrap();
    let diagnostic = json!({"code": "image_not_seen", "detail": "prior attempt"});
    let failed_attempt = |writer: &V2AuditWriter, step_id: &str| {
        writer
            .emit(V2AuditEventKind::StepStarted {
                step_id: step_id.into(),
            })
            .unwrap();
        writer
            .emit(V2AuditEventKind::StepFinished {
                step_id: step_id.into(),
                lock_wait_ms: None,
                outcome: "error".into(),
                error_code: Some("image_not_seen".into()),
                error_diagnostic: Some(diagnostic.clone()),
                error_message: Some("the picture was not read".into()),
            })
            .unwrap();
    };
    failed_attempt(&writer, "guarded");
    writer
        .emit(V2AuditEventKind::StepSkipped {
            step_id: "guarded".into(),
            reason: "when: false".into(),
        })
        .unwrap();
    failed_attempt(&writer, "denied_step");
    writer
        .emit(V2AuditEventKind::StepDenied {
            step_id: "denied_step".into(),
            reason: "denied by policy".into(),
        })
        .unwrap();
    let result = V2JobRunResult {
        run_id: run.run_id.clone(),
        job_name: run.job_id.clone(),
        success: true,
        evidence_hold: None,
        forge_hold: None,
        child_cancelled: false,
        pipeline: json!({}),
        message: None,
        failure_code: None,
        events_emitted: 0,
        parked: None,
    };
    finalize_v2_pipeline_run(
        &runtime,
        &run,
        &input,
        started,
        Utc::now(),
        Ok(&result),
        V2RunFinalizationOptions::DETACHED_WORKER,
    )
    .unwrap();

    let expected = [
        ("guarded", "skipped", "when: false"),
        ("denied_step", "denied", "denied by policy"),
    ];
    let audit_steps = runtime
        .stored()
        .collect_run_audit_steps(&run.run_id)
        .unwrap();
    for (step_id, outcome, reason) in expected {
        let step = audit_steps
            .iter()
            .find(|step| step.step_id == step_id)
            .unwrap_or_else(|| panic!("missing audit step {step_id}: {audit_steps:?}"));
        assert_eq!(
            step.outcome.as_ref().map(|o| o.as_str()),
            Some(outcome),
            "{step_id}"
        );
        assert_eq!(step.error_message.as_deref(), Some(reason), "{step_id}");
        assert_eq!(step.error_code, None, "{step_id}");
        assert_eq!(step.error_diagnostic, None, "{step_id}");
    }

    let stored = get_job_run_backend(runtime.stored(), &run.run_id)
        .unwrap()
        .unwrap();
    let row = job_run_to_json(&stored, None);
    let displayed = run_display_steps(&stored, || {
        runtime
            .stored()
            .collect_run_audit_steps(&run.run_id)
            .unwrap()
    });
    for (step_id, _, _) in expected {
        let step = row["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|step| step["target_id"] == step_id)
            .unwrap_or_else(|| panic!("missing stored step {step_id}: {row}"));
        assert_eq!(step["error_code"], json!(null), "{step_id}");
        assert_eq!(step["error_sentence"], json!(null), "{step_id}");
        let shown = displayed
            .records
            .iter()
            .find(|step| step.target_id == step_id)
            .unwrap_or_else(|| panic!("missing displayed step {step_id}"));
        assert_eq!(shown.error_code, None, "{step_id}");
        assert_eq!(shown.error_sentence(), None, "{step_id}");
        assert_eq!(shown.error_diagnostic, None, "{step_id}");
    }
}

/// Commit `competing` to `run_id`'s stored state after `writer` has started
/// and before its first write lands: a second connection holds the write lock
/// with the change until `writer` waits for it. A writer that read the state
/// before its write transaction overwrites the change.
fn with_competing_state_write<T: Send + 'static>(
    runtime: &Run,
    run_id: &str,
    run_state: Option<JobRunState>,
    competing: impl FnOnce(&mut PipelineState),
    writer: impl FnOnce(&Run) -> T + Send + 'static,
) -> T {
    use std::cell::RefCell;
    use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
    use std::time::Duration;

    thread_local! {
        static UNLOCK: RefCell<Option<(SyncSender<()>, Receiver<()>)>> =
            const { RefCell::new(None) };
    }

    let run = get_job_run_backend(runtime.stored(), run_id)
        .unwrap()
        .unwrap();
    let mut state = app::run::read_run_state(runtime.stored(), run_id)
        .unwrap()
        .unwrap_or_else(|| {
            PipelineState::new(
                run.run_id.clone(),
                run.job_id.clone(),
                run.input.clone().unwrap_or_else(|| json!({})),
            )
        });
    competing(&mut state);

    let store = runtime.stored().sqlite_store().unwrap();
    let path = store
        .connection()
        .lock()
        .unwrap()
        .path()
        .unwrap()
        .to_owned();
    let workspace_id = runtime.base().workspace_id().unwrap();
    let mut connection = rusqlite::Connection::open(path).unwrap();
    let transaction = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    transaction
        .execute(
            "INSERT INTO job_run_states(workspace_id, run_id, pipeline_state_json) \
             VALUES (?1, ?2, ?3) ON CONFLICT(workspace_id, run_id) \
             DO UPDATE SET pipeline_state_json = excluded.pipeline_state_json",
            rusqlite::params![workspace_id, run_id, serde_json::to_string(&state).unwrap()],
        )
        .unwrap();
    if let Some(run_state) = run_state {
        transaction
            .execute(
                "UPDATE job_runs SET state = ?3 WHERE workspace_id = ?1 AND run_id = ?2",
                rusqlite::params![workspace_id, run_id, run_state.to_string()],
            )
            .unwrap();
    }
    let (waiting_tx, waiting_rx) = sync_channel(1);
    let (committed_tx, committed_rx) = sync_channel(1);
    store
        .connection()
        .lock()
        .unwrap()
        .busy_handler(Some(|_| {
            UNLOCK.with(|gate| {
                let Some((waiting, committed)) = gate.borrow_mut().take() else {
                    return false;
                };
                waiting.send(()).unwrap();
                committed.recv_timeout(Duration::from_secs(5)).is_ok()
            })
        }))
        .unwrap();
    let worker_runtime = runtime.clone();
    let worker = std::thread::spawn(move || {
        UNLOCK.with(|gate| *gate.borrow_mut() = Some((waiting_tx, committed_rx)));
        writer(&worker_runtime)
    });
    waiting_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the writer reached the competing transaction");
    transaction.commit().unwrap();
    committed_tx.send(()).unwrap();
    let result = worker.join().unwrap();
    store
        .connection()
        .lock()
        .unwrap()
        .busy_handler(None::<fn(i32) -> bool>)
        .unwrap();
    result
}

fn write_operator_controls(state: &mut PipelineState) {
    let now = Utc::now();
    assert!(state.set_drain_worker_limit(2, 8, "operator".into(), None, None));
    assert!(state.extend_drain_window(
        now,
        now + chrono::Duration::hours(1),
        "operator".into(),
        None
    ));
    assert!(state.set_drain_cancel("operator".into(), "fixture".into(), Some("stop".into())));
    state.task_cancellation_policy = Some(TaskCancellationPolicy {
        block: false,
        note: "operator: stop".into(),
        provenance: None,
    });
}

fn assert_operator_controls(state: &PipelineState, case: &str) {
    let drain = &state.pull_drain;
    assert_eq!(state.effective_max_active_leaf_runs(8), 2, "{case}");
    assert!(drain.drain_window_extension.is_some(), "{case}");
    assert_eq!(
        drain
            .drain_admissions_stop
            .as_ref()
            .map(|stop| stop.actor.as_str()),
        Some("operator"),
        "{case}"
    );
    assert!(drain.drain_cancel.is_some(), "{case}");
    assert!(state.task_cancellation_policy.is_some(), "{case}");
}

fn interleaving_fixture(job: &str) -> (tempfile::TempDir, Run, JobRun) {
    let root = tempfile::tempdir().unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    let jobs_dir = global.join("resources/jobs");
    std::fs::create_dir_all(&jobs_dir).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(
        jobs_dir.join("interleaving_fixture.yaml"),
        serde_json::to_string(&json!({
            "schemaVersion": 2, "kind": "Job",
            "metadata": {"name": "interleaving_fixture"},
            "spec": {"state": "enabled", "steps": [{"id": "inspect", "spec": {
                "type": "deterministic", "action": "list_backlog_tasks", "config": {}
            }}]}
        }))
        .unwrap(),
    )
    .unwrap();
    let runtime = crate::composition::from_roots(&global, &workspace).unwrap();
    let run = runtime
        .stored()
        .stores()
        .jobs()
        .insert_job_run(job, 1, Utc::now(), Some(json!({})), None)
        .unwrap();
    (root, runtime, run)
}

fn started(runtime: &Run, run: &JobRun) {
    runtime
        .stored()
        .stores()
        .jobs()
        .mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
        .unwrap();
}

fn completion_events(runtime: &Run, run_id: &str) -> Vec<String> {
    runtime
        .base()
        .event_log()
        .snapshot()
        .into_iter()
        .filter_map(|event| match event {
            OrbitEvent::JobRunCompleted {
                run_id: completed,
                state,
                ..
            } if completed == run_id => Some(state),
            _ => None,
        })
        .collect()
}

/// Controls an operator writes while a queued run is being seeded hold for a
/// new run and win over the ones a resumed run copies from its source.
#[test]
fn seeding_keeps_controls_written_while_it_runs() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &seeding_keeps_controls_written_while_it_runs,
    )) {
        return;
    }
    for resumed in [false, true] {
        let case = format!("resumed={resumed}");
        let (_root, runtime, source) = interleaving_fixture("interleaving_fixture");
        let jobs = runtime.stored().stores().jobs();
        started(&runtime, &source);
        let mut progress =
            PipelineState::new(source.run_id.clone(), source.job_id.clone(), json!({}));
        progress.record_step(0, JobRunState::Success, Some(json!({"done": true})), None);
        assert!(progress.set_drain_worker_limit(5, 8, "source".into(), None, None));
        assert!(progress.set_drain_admissions_stop("source".into(), None));
        write_run_state(runtime.stored(), &source.run_id, &progress).unwrap();
        jobs.finalize_job_run(&source.run_id, JobRunState::Failed, Utc::now(), Some(0))
            .unwrap();
        let before = app::run::read_run_state(runtime.stored(), &source.run_id).unwrap();

        let target = jobs
            .insert_job_run(
                &source.job_id,
                2,
                Utc::now(),
                Some(json!({})),
                resumed.then(|| source.run_id.clone()),
            )
            .unwrap();
        let (source_id, target_run) = (source.run_id.clone(), target.clone());
        with_competing_state_write(
            &runtime,
            &target.run_id,
            None,
            write_operator_controls,
            move |rt| {
                let plan = resumed.then(|| plan_job_run_resume(rt, &source_id).unwrap());
                seed_v2_pipeline_run(
                    rt.host(),
                    &target_run,
                    &json!({}),
                    plan.as_ref(),
                    JobRunTrigger::cli(),
                )
            },
        )
        .unwrap();

        let seeded = app::run::read_run_state(runtime.stored(), &target.run_id)
            .unwrap()
            .unwrap();
        assert_operator_controls(&seeded, &case);
        assert_eq!(seeded.run_id, target.run_id, "{case}");
        assert!(seeded.trigger.is_some(), "{case}");
        assert_eq!(seeded.step_states.contains_key(&0), resumed, "{case}");
        assert_eq!(
            app::run::read_run_state(runtime.stored(), &source.run_id).unwrap(),
            before,
            "{case}: seeding never writes to the source run"
        );
    }
}

/// A control written while a run finishes survives. A run cancelled in that
/// window stays cancelled: the late worker adds no step, cleans nothing up and
/// reports no completion, wherever the cancel lands. The same holds when
/// another writer finished the run with the same outcome or deleted it.
#[test]
fn finishing_keeps_controls_and_a_cancel_written_while_it_runs() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &finishing_keeps_controls_and_a_cancel_written_while_it_runs,
    )) {
        return;
    }
    for case in [
        "not cancelled",
        "cancelled before",
        "cancelled after the summary",
        "cancelled after the step",
        "succeeded elsewhere",
        "deleted",
    ] {
        // This job owns a worktree, so a successful finish cleans it up.
        let (_root, runtime, run) = interleaving_fixture("task_pr_pipeline");
        started(&runtime, &run);
        write_run_state(
            runtime.stored(),
            &run.run_id,
            &PipelineState::new(run.run_id.clone(), run.job_id.clone(), json!({})),
        )
        .unwrap();
        // Another writer ends the run as the worker's own write lands: its
        // summary, recognized by its pipeline, or its success step.
        let summary = "AFTER UPDATE ON job_run_states \
                       WHEN NEW.pipeline_state_json LIKE '%\"inspect\"%'";
        let ended_elsewhere = match case {
            "cancelled after the summary" => Some((summary, "cancelled")),
            "cancelled after the step" => Some(("AFTER INSERT ON job_run_steps", "cancelled")),
            "succeeded elsewhere" => Some((summary, "success")),
            _ => None,
        }
        .map(|(point, state)| (point, format!("UPDATE job_runs SET state = '{state}'")))
        .or_else(|| (case == "deleted").then(|| (summary, "DELETE FROM job_runs".to_string())));
        if let Some((point, change)) = ended_elsewhere {
            runtime
                .stored()
                .sqlite_store()
                .unwrap()
                .connection()
                .lock()
                .unwrap()
                .execute_batch(&format!(
                    "CREATE TRIGGER ended_elsewhere {point} \
                     BEGIN {change} \
                     WHERE workspace_id = NEW.workspace_id AND run_id = NEW.run_id; END;"
                ))
                .unwrap();
        }
        let finishing = run.clone();
        with_competing_state_write(
            &runtime,
            &run.run_id,
            (case == "cancelled before").then_some(JobRunState::Cancelled),
            move |state| {
                write_operator_controls(state);
                if case == "cancelled before" {
                    state.pipeline = json!({"cancelled": true});
                }
            },
            move |rt| {
                let result = V2JobRunResult {
                    run_id: finishing.run_id.clone(),
                    job_name: finishing.job_id.clone(),
                    success: true,
                    evidence_hold: None,
                    forge_hold: None,
                    child_cancelled: false,
                    pipeline: json!({"inspect": {"done": true}}),
                    message: None,
                    failure_code: None,
                    events_emitted: 0,
                    parked: None,
                };
                finalize_v2_pipeline_run(
                    rt,
                    &finishing,
                    &json!({}),
                    Utc::now(),
                    Utc::now(),
                    Ok(&result),
                    V2RunFinalizationOptions::DETACHED_WORKER,
                )
            },
        )
        .unwrap();

        let completions = completion_events(&runtime, &run.run_id);
        if case == "deleted" {
            let row = get_job_run_backend(runtime.stored(), &run.run_id).unwrap();
            assert!(row.is_none(), "{case}");
            assert_eq!(completions, Vec::<String>::new(), "{case}");
            continue;
        }
        let stored = app::run::read_run_state(runtime.stored(), &run.run_id)
            .unwrap()
            .unwrap();
        assert_operator_controls(&stored, case);
        let recorded = get_job_run_backend(runtime.stored(), &run.run_id)
            .unwrap()
            .unwrap();
        let cleaned = stored.pipeline.get("worktree_cleanup").is_some();
        if case == "not cancelled" {
            assert_eq!(recorded.state, JobRunState::Success, "{case}");
            assert_eq!(stored.pipeline["inspect"], json!({"done": true}), "{case}");
            assert_eq!(recorded.steps.len(), 1, "{case}: {:?}", recorded.steps);
            assert_eq!(completions, ["success"], "{case}");
            assert!(cleaned, "{case}");
            continue;
        }
        let ended = if case == "succeeded elsewhere" {
            JobRunState::Success
        } else {
            JobRunState::Cancelled
        };
        assert_eq!(recorded.state, ended, "{case}");
        assert_eq!(completions, Vec::<String>::new(), "{case}");
        assert!(
            !cleaned,
            "{case}: only the worker that ended the run cleans up"
        );
        if case == "cancelled before" {
            assert_eq!(stored.pipeline, json!({"cancelled": true}), "{case}");
        }
        // The step this worker recorded while the run was live stays, and so
        // does the record that a later outcome conflicted.
        let steps = recorded
            .steps
            .iter()
            .map(|step| step.error_code.as_deref().unwrap_or("success step"))
            .collect::<Vec<_>>();
        let expected: &[&str] = match case {
            "cancelled after the summary" => &["terminal_outcome_conflict"],
            "cancelled after the step" => &["success step", "terminal_outcome_conflict"],
            _ => &[],
        };
        assert_eq!(steps, expected, "{case}");
    }
}

/// The first state a run stores is its seed, in one write: an update that
/// follows an empty document would be refused here.
#[test]
fn seeding_a_run_without_state_stores_no_empty_document_first() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &seeding_a_run_without_state_stores_no_empty_document_first,
    )) {
        return;
    }
    let (_root, runtime, run) = interleaving_fixture("interleaving_fixture");
    runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .connection()
        .lock()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER one_write BEFORE UPDATE ON job_run_states \
             BEGIN SELECT RAISE(ABORT, 'a second state write'); END;",
        )
        .unwrap();
    seed_v2_pipeline_run(runtime.host(), &run, &json!({}), None, JobRunTrigger::cli()).unwrap();
    let seeded = app::run::read_run_state(runtime.stored(), &run.run_id)
        .unwrap()
        .unwrap();
    assert!(seeded.trigger.is_some());
}

/// The cleanup report adds one entry to the finished run's stored state.
#[test]
fn a_cleanup_report_keeps_state_written_while_it_runs() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &a_cleanup_report_keeps_state_written_while_it_runs,
    )) {
        return;
    }
    let (_root, runtime, run) = interleaving_fixture("task_pr_pipeline");
    started(&runtime, &run);
    write_run_state(
        runtime.stored(),
        &run.run_id,
        &PipelineState::new(run.run_id.clone(), run.job_id.clone(), json!({})),
    )
    .unwrap();
    runtime
        .stored()
        .stores()
        .jobs()
        .finalize_job_run(&run.run_id, JobRunState::Success, Utc::now(), Some(0))
        .unwrap();
    let run_id = run.run_id.clone();
    with_competing_state_write(
        &runtime,
        &run.run_id,
        None,
        write_operator_controls,
        move |rt| record_delivered_worktree_cleanup(rt, &run_id),
    );
    let stored = app::run::read_run_state(runtime.stored(), &run.run_id)
        .unwrap()
        .unwrap();
    assert_operator_controls(&stored, "cleanup");
    assert!(stored.pipeline.get("worktree_cleanup").is_some());
}

/// The clock resumes only a stored `pr_open` quota hold, and nothing resumes an
/// explicit source repair, so the task comment promises the clock only for a
/// stored hold.
#[test]
fn pr_open_quota_comment_promises_the_clock_only_for_a_stored_hold() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &pr_open_quota_comment_promises_the_clock_only_for_a_stored_hold,
    )) {
        return;
    }
    let reset = u64::try_from(Utc::now().timestamp()).unwrap() + 3_600;
    for (case, promised) in [
        ("stored", "the clock resumes this run automatically"),
        ("not stored", "the clock does not resume this run"),
        ("source repair", "covers one attempt only"),
    ] {
        let root = tempfile::tempdir().unwrap();
        let global = root.path().join("global");
        let workspace = root.path().join("repo/.orbit");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        let runtime = crate::composition::from_roots(&global, &workspace).unwrap();
        let task_id = app::task::add_task(
            &runtime,
            app::task::TaskAddParams {
                title: "Held delivery".into(),
                description: "Fixture".into(),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        let started = Utc::now();
        let mut input = json!({"task_ids": [task_id]});
        if case == "source repair" {
            input[orbit_types::workflow::SOURCE_REPAIR_KEY] = json!({});
        }
        let jobs = runtime.stored().stores().jobs();
        let run = jobs
            .insert_job_run("task_pr_pipeline", 1, started, Some(input.clone()), None)
            .unwrap();
        jobs.mark_job_run_running(&run.run_id, started, std::process::id())
            .unwrap();
        write_run_state(
            runtime.stored(),
            &run.run_id,
            &PipelineState::new(run.run_id.clone(), run.job_id.clone(), input.clone()),
        )
        .unwrap();
        if case == "not stored" {
            runtime
                .stored()
                .sqlite_store()
                .unwrap()
                .connection()
                .lock()
                .unwrap()
                .execute_batch(
                    "CREATE TRIGGER hold_not_stored BEFORE UPDATE ON job_run_states \
                     WHEN NEW.pipeline_state_json LIKE '%pr_open_graphql_quota_hold%' \
                     BEGIN SELECT RAISE(ABORT, 'hold not stored'); END; \
                     CREATE TRIGGER hold_not_inserted BEFORE INSERT ON job_run_states \
                     WHEN NEW.pipeline_state_json LIKE '%pr_open_graphql_quota_hold%' \
                     BEGIN SELECT RAISE(ABORT, 'hold not stored'); END;",
                )
                .unwrap();
        }
        let refused = orbit_common::OrbitError::DeliveryRefused {
            refusal: orbit_types::workflow::DeliveryRefusal::ForgeObservationUnavailable,
            message: "held".into(),
            cause: Some(orbit_types::workflow::HeldStepCause::PrOpenGraphqlQuota {
                reset_epoch_seconds: reset,
                delivery_task_ids: vec![task_id.clone()],
            }),
        };
        finalize_v2_pipeline_run(
            &runtime,
            &run,
            &input,
            started,
            Utc::now(),
            Err(&refused),
            V2RunFinalizationOptions::DETACHED_WORKER,
        )
        .unwrap();

        let stored = get_job_run_backend(runtime.stored(), &run.run_id)
            .unwrap()
            .unwrap();
        assert_eq!(stored.state, JobRunState::Held, "{case}");
        let hold = jobs
            .read_run_state(&run.run_id)
            .unwrap()
            .and_then(|state| state.pull_drain.pr_open_graphql_quota_hold);
        assert_eq!(hold.is_some(), case == "stored", "{case}");
        let comments = app::task::get_task_comments(runtime.stored(), &task_id).unwrap();
        let [comment] = comments.as_slice() else {
            panic!("{case}: expected one comment: {comments:?}");
        };
        assert!(comment.message.contains(promised), "{case}: {comment:?}");
    }
}
