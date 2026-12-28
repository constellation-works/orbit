// Per-job streak reads must not walk other jobs' retained history.
#[test]
fn per_job_recency_reads_do_not_scan_unrelated_runs() {
    use orbit_store::contract::{JobRunOrder, JobRunQuery};
    use rusqlite::StatementStatus;
    use rusqlite::trace::{TraceEvent, TraceEventCodes};

    let store = Store::open_in_memory().unwrap();
    let connection = store.connection();
    // A fixed cohort, rather than concurrent traffic or a wall-clock bound,
    // makes the repeated workspace scan reproducible on any host.
    connection
        .lock()
        .unwrap()
        .execute_batch(
            "WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<1000)
             INSERT INTO job_runs(run_id, workspace_id, job_id, attempt, state, scheduled_at, created_at)
             SELECT 'other-' || n, 'ws_recency', 'other-job', 1,
                    CASE n%3 WHEN 0 THEN 'success' WHEN 1 THEN 'failed' ELSE 'interrupted' END,
                    '2026-11-01T00:00:00+00:00', '2026-11-01T00:00:00+00:00' FROM ids;",
        )
        .unwrap();
    let instructions = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let observed = instructions.clone();
    connection
        .lock()
        .unwrap()
        .trace_v2(
            TraceEventCodes::SQLITE_TRACE_PROFILE,
            Some(move |event: TraceEvent<'_>| {
                if let TraceEvent::Profile(statement, _) = event {
                    observed.fetch_add(
                        statement.get_status(StatementStatus::VmStep) as u64,
                        std::sync::atomic::Ordering::Relaxed,
                    );
                }
            }),
        )
        .unwrap();
    let runs = store
        .read()
        .unwrap()
        .job_run()
        .list(
            "ws_recency",
            &JobRunQuery {
                job_id: Some("job-without-runs".into()),
                states: vec![
                    JobRunState::Success,
                    JobRunState::Failed,
                    JobRunState::Interrupted,
                ],
                order_by: JobRunOrder::Recency,
                limit: Some(100),
                include_steps: false,
                ..Default::default()
            },
        )
        .unwrap();
    assert!(runs.is_empty());
    let instructions = instructions.load(std::sync::atomic::Ordering::Relaxed);
    assert!(instructions > 0, "the public store read must be observed");
    assert!(
        instructions < 1000,
        "per-job streak reads must seek the job prefix rather than scan unrelated history (ORB-22917): {instructions} SQLite instructions"
    );
}

// The scheduler asks this for every event-driven routine in every pass, also
// for one that has not run yet.
#[test]
fn a_routine_read_among_a_jobs_newest_runs_ends_at_the_window() {
    use orbit_store::contract::JobRunQuery;
    use rusqlite::StatementStatus;
    use rusqlite::trace::{TraceEvent, TraceEventCodes};
    use std::sync::atomic::{AtomicU64, Ordering};

    let read = |history: usize| {
        let store = Store::open_in_memory().unwrap();
        let connection = store.connection();
        // The routine's own runs are the 5th newest and the 20th newest.
        connection
            .lock()
            .unwrap()
            .execute_batch(&format!(
                "WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<{history})
                 INSERT INTO job_runs(run_id, workspace_id, job_id, attempt, state, scheduled_at, created_at)
                 SELECT 'run-' || n, 'ws', 'shared', 1, 'failed',
                        strftime('%Y-%m-%dT%H:%M:%S+00:00', '2026-11-01', '-' || n || ' minutes'),
                        strftime('%Y-%m-%dT%H:%M:%S+00:00', '2026-11-01', '-' || n || ' minutes') FROM ids;
                 INSERT INTO job_run_states(workspace_id, run_id, pipeline_state_json)
                 SELECT 'ws', run_id, CASE WHEN run_id IN ('run-5', 'run-20')
                        THEN '{{\"trigger\":{{\"routine\":\"rare\"}}}}' ELSE '{{}}' END FROM job_runs;"
            ))
            .unwrap();
        let steps = Arc::new(AtomicU64::new(0));
        let observed = steps.clone();
        connection
            .lock()
            .unwrap()
            .trace_v2(
                TraceEventCodes::SQLITE_TRACE_PROFILE,
                Some(move |event: TraceEvent<'_>| {
                    if let TraceEvent::Profile(statement, _) = event {
                        let count = statement.get_status(StatementStatus::VmStep) as u64;
                        observed.fetch_add(count, Ordering::Relaxed);
                    }
                }),
            )
            .unwrap();
        let among = |newest| {
            let query = JobRunQuery {
                job_id: Some("shared".into()),
                trigger_routine: Some("rare".into()),
                among_newest_of_job: newest,
                limit: Some(3),
                include_steps: false,
                ..Default::default()
            };
            let runs = store.read().unwrap().job_run().list("ws", &query).unwrap();
            runs.into_iter().map(|run| run.run_id).collect::<Vec<_>>()
        };
        assert_eq!(among(Some(19)), ["run-5"]);
        assert_eq!(among(Some(20)), ["run-5", "run-20"]);
        let bounded = steps.load(Ordering::Relaxed);
        assert_eq!(among(None), ["run-5", "run-20"]);
        assert_eq!(among(Some(history * 2)), ["run-5", "run-20"]);
        bounded
    };
    let short = read(40);
    assert!(short > 0, "the public store read must be observed");
    assert_eq!(short, read(2000), "a longer history costs no more");
}

#[test]
fn corrupt_audit_and_joined_step_timestamps_report_selected_columns() {
    use orbit_store::contract::JobRunStepTargetQuery;

    let store = Store::open_in_memory().unwrap();
    let connection = store.connection();
    connection.lock().unwrap().execute_batch(
        "INSERT INTO audit_events(execution_id, timestamp, command, role, status, exit_code, duration_ms, working_directory, pid)
         VALUES ('bad', 'not-a-timestamp', 'test', 'test', 'success', 0, 0, '.', 1);
         INSERT INTO job_runs(run_id, workspace_id, job_id, attempt, state, scheduled_at, created_at)
         VALUES ('run', 'ws', 'job', 1, 'success', '2026-11-01T00:00:00+00:00', '2026-11-01T00:00:00+00:00');
         INSERT INTO job_run_steps(workspace_id, run_id, step_index, target_type, target_id, state, started_at)
         VALUES ('ws', 'run', 0, 'activity', 'target', 'success', NULL);"
    ).unwrap();
    let error = store
        .read()
        .unwrap()
        .audit_event()
        .get(1)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("Conversion error from type Text at index: 2"),
        "{error}"
    );

    let query = JobRunStepTargetQuery {
        step_target_id: Some("target".into()),
        ..Default::default()
    };
    let rows = store
        .read()
        .unwrap()
        .job_run()
        .list_with_step_target("ws", &query)
        .unwrap();
    assert!(rows[0].steps[0].started_at.is_none());
    connection
        .lock()
        .unwrap()
        .execute(
            "UPDATE job_run_steps SET started_at = 'not-a-timestamp'",
            [],
        )
        .unwrap();
    let error = store
        .read()
        .unwrap()
        .job_run()
        .list_with_step_target("ws", &query)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("Conversion error from type Text at index: 22"),
        "{error}"
    );
}
