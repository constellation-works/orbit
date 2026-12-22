use chrono::Utc;
use orbit_common::OrbitError;
use orbit_core::runtime::JobRuns;
use orbit_store::Store;
use orbit_store::contract::{ChildJobRunAdmissionOutcome, ChildJobRunAdmissionParams};
use orbit_types::workflow::{JobRunState, PipelineState, RunStateUpdate};
use serde_json::json;

//  A run's pipeline state lives beside its listing row, never in it. Every
//  run listing reads `job_runs` alone, so a multi-megabyte checkpoint must
//  leave that table without a single overflow page, whichever path wrote it.

fn count_job_rows(store: &Store, sql: &str) -> i64 {
    store
        .connection()
        .lock()
        .unwrap()
        .query_row(sql, [], |row| row.get(0))
        .expect(sql)
}

#[test]
fn large_pipeline_state_never_overflows_the_listing_row() {
    let store = Store::open_in_memory().expect("memory store");
    let jobs = JobRuns::shared(store.clone(), "ws_a");
    let payload = "x".repeat(2 * 1024 * 1024);

    // Initialize, overwrite, and read-modify-write a parent's state.
    let parent = jobs
        .insert_job_run("task_auto_pipeline", 1, Utc::now(), None, None)
        .expect("insert parent");
    let mut state = PipelineState::new(
        parent.run_id.clone(),
        parent.job_id.clone(),
        json!({ "payload": payload }),
    );
    assert!(jobs.initialize_run_state(&parent.run_id, &state).unwrap());
    state
        .rebase_recovery_checkpoints
        .insert("first".into(), json!(payload));
    jobs.write_run_state(&parent.run_id, &state).unwrap();
    jobs.update_run_state(&parent.run_id, &mut |_, state| {
        state
            .rebase_recovery_checkpoints
            .insert("second".into(), json!(payload));
        Ok(())
    })
    .unwrap();
    jobs.mark_job_run_running(&parent.run_id, Utc::now(), std::process::id())
        .unwrap();

    // Admit a child, which writes its state and the parent's in one step.
    let ChildJobRunAdmissionOutcome::Admitted(child) = jobs
        .admit_child_job_run(&ChildJobRunAdmissionParams {
            parent_run_id: parent.run_id.clone(),
            parent_step_id: None,
            job_id: "task_pr_pipeline".into(),
            action: "dispatch".into(),
            blocking: false,
            attempt: 1,
            scheduled_at: Utc::now(),
            input: Some(json!({
                "task_ids": ["T-1", 13, null, {}, "", " T-1 "],
                "task_id": "T-2",
                "nested": {"task_ids": ["T-3"]},
            })),
        })
        .unwrap()
    else {
        panic!("child admission refused");
    };
    // Row-only rewrites keep the state they did not touch.
    jobs.finalize_job_run(&child.run_id, JobRunState::Cancelled, Utc::now(), None)
        .unwrap();

    assert_eq!(
        count_job_rows(
            &store,
            "SELECT COUNT(*) FROM dbstat WHERE name = 'job_runs' AND pagetype = 'overflow'"
        ),
        0,
        "job_runs gained overflow pages: run listings would walk every checkpoint again"
    );
    let parent_state = jobs.read_run_state(&parent.run_id).unwrap().unwrap();
    assert_eq!(parent_state.rebase_recovery_checkpoints.len(), 2);
    assert_eq!(parent_state.child_dispatches.len(), 1);
    assert!(jobs.read_run_state(&child.run_id).unwrap().is_some());
    let listed = jobs
        .list_job_runs_filtered(&Default::default())
        .expect("list runs");
    assert_eq!(listed.len(), 2);
    let projected = jobs
        .job_run_task_ids(&orbit_store::contract::JobRunQuery {
            job_id: Some("task_pr_pipeline".into()),
            states: vec![JobRunState::Cancelled],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        projected,
        ["T-1".to_string(), "T-2".to_string()].into_iter().collect(),
        "task binding projection must not depend on large checkpoints"
    );
    // A per-task listing honours the same bindings: text array elements and
    // a text top-level `task_id`, never nested or non-text values.
    for (task, owned) in [
        ("T-1", true),
        ("T-2", true),
        (" T-1 ", true),
        ("T-3", false),
    ] {
        let runs = jobs
            .list_job_runs_filtered(&orbit_store::contract::JobRunQuery {
                task_id: Some(task.into()),
                ..Default::default()
            })
            .unwrap();
        let ids: Vec<_> = runs.iter().map(|run| run.run_id.as_str()).collect();
        let expected: Vec<&str> = if owned {
            vec![child.run_id.as_str()]
        } else {
            vec![]
        };
        assert_eq!(ids, expected, "runs owned by {task:?}");
    }
    for query in [
        orbit_store::contract::JobRunQuery {
            job_id: Some("task_auto_pipeline".into()),
            ..Default::default()
        },
        orbit_store::contract::JobRunQuery {
            states: vec![JobRunState::Failed],
            ..Default::default()
        },
        orbit_store::contract::JobRunQuery {
            limit: Some(0),
            ..Default::default()
        },
    ] {
        assert!(jobs.job_run_task_ids(&query).unwrap().is_empty());
    }
    assert!(
        JobRuns::shared(store.clone(), "foreign")
            .job_run_task_ids(&Default::default())
            .unwrap()
            .is_empty()
    );

    // Deleting a run deletes its state.
    jobs.delete_job_run(&child.run_id).unwrap();
    assert!(jobs.read_run_state(&child.run_id).unwrap().is_none());
    assert_eq!(
        count_job_rows(&store, "SELECT COUNT(*) FROM job_run_states"),
        1
    );
}

/// A run that recorded a plain step, a fan-out with a fan-in alias, a nested
/// compound entry and a pipeline patch, the way checkpoints record them.
fn checkpointed_state(run_id: &str, job_id: &str) -> PipelineState {
    let mut state = PipelineState::new(run_id.into(), job_id.into(), json!({"task_ids": ["T-1"]}));
    let collect = json!({"evidence": "x".repeat(4096)});
    state.record_step(0, JobRunState::Success, Some(collect.clone()), None);
    state.record_pipeline_output("collect", collect);
    let pilots = json!([{"run_id": "jrun-child", "status": "success"}]);
    state.record_step(1, JobRunState::Success, Some(pilots.clone()), None);
    state.record_compound_outputs(1, [("pilot_results".to_string(), pilots.clone())].into());
    state.record_pipeline_output("pilot_results", pilots.clone());
    state.record_pipeline_output("pilots", pilots);
    state.record_step(
        2,
        JobRunState::Success,
        Some(json!({"phase": "commit"})),
        Some(json!({"commit_sha": "abc123"})),
    );
    state.record_child_dispatch(orbit_types::workflow::ChildDispatch::submitted(
        "jrun-child".into(),
        "task_pilot_pipeline".into(),
        "invoke_and_wait".into(),
        true,
        false,
        Utc::now(),
    ));
    state
}

#[test]
fn only_runs_that_cannot_resume_drop_their_resume_state() {
    let store = Store::open_in_memory().expect("memory store");
    let jobs = JobRuns::shared(store.clone(), "ws_a");
    let stored_json = |run_id: &str| -> serde_json::Value {
        let raw: String = store
            .connection()
            .lock()
            .unwrap()
            .query_row(
                "SELECT pipeline_state_json FROM job_run_states WHERE run_id = ?1",
                [run_id],
                |row| row.get(0),
            )
            .unwrap();
        serde_json::from_str(&raw).unwrap()
    };

    for finished in [
        JobRunState::Success,
        JobRunState::Cancelled,
        JobRunState::Failed,
        JobRunState::Timeout,
        JobRunState::Interrupted,
        JobRunState::Held,
    ] {
        let run = jobs
            .insert_job_run("ci_failure_sweep_pipeline", 1, Utc::now(), None, None)
            .unwrap();
        let checkpointed = checkpointed_state(&run.run_id, &run.job_id);
        jobs.write_run_state(&run.run_id, &checkpointed).unwrap();
        jobs.mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
            .unwrap();
        jobs.finalize_job_run(&run.run_id, finished, Utc::now(), Some(0))
            .unwrap();

        let state = jobs.read_run_state(&run.run_id).unwrap().unwrap();
        if !matches!(finished, JobRunState::Success | JobRunState::Cancelled) {
            assert_eq!(
                state, checkpointed,
                "{finished} must keep what resume reads"
            );
            continue;
        }
        let raw = stored_json(&run.run_id);
        assert_eq!(
            raw["step_outputs"],
            json!({"2": {"phase": "commit"}}),
            "{finished}: only the output the pipeline never held keeps a copy: {raw}"
        );
        assert_eq!(raw["pipeline_patches"], json!({}), "{finished}: {raw}");
        assert!(raw.get("compound_outputs").is_none(), "{finished}: {raw}");
        assert_eq!(state.pipeline, checkpointed.pipeline, "{finished}");
        assert_eq!(state.step_states, checkpointed.step_states, "{finished}");
        assert_eq!(state.child_dispatches, checkpointed.child_dispatches);
        for index in [0, 1, 2] {
            assert_eq!(
                state.step_output(index),
                checkpointed.step_output(index),
                "{finished}: step {index} stays readable"
            );
        }

        // Neither a late checkpoint nor a whole-snapshot write restores them.
        jobs.update_run_state(&run.run_id, &mut |_, state| {
            state.record_step(3, JobRunState::Success, Some(json!({"late": true})), None);
            state.record_pipeline_output("late", json!({"late": true}));
            Ok(())
        })
        .unwrap();
        jobs.write_run_state(&run.run_id, &checkpointed).unwrap();
        let raw = stored_json(&run.run_id);
        assert_eq!(
            raw["step_outputs"],
            json!({"2": {"phase": "commit"}}),
            "{finished}: {raw}"
        );
        assert!(raw.get("compound_outputs").is_none(), "{finished}: {raw}");
    }
}

#[test]
fn stored_step_wait_is_updated_and_hydrated_by_single_and_batched_reads() {
    use orbit_store::JobRunStepParams;
    use orbit_types::workflow::JobTargetType;
    let store = Store::open_in_memory().unwrap();
    let jobs = JobRuns::shared(store, "timing");
    let run = jobs
        .insert_job_run("leaf", 1, Utc::now(), None, None)
        .unwrap();
    let mut step = JobRunStepParams {
        step_index: 0,
        target_type: JobTargetType::Activity,
        target_id: "sync_base".into(),
        started_at: Utc::now(),
        finished_at: Utc::now(),
        duration_ms: Some(100),
        lock_wait_ms: Some(42),
        exit_code: None,
        agent_response_json: None,
        state: JobRunState::Failed,
        error_code: None,
        error_message: None,
    };
    for expected in [Some(42), Some(0), None] {
        step.lock_wait_ms = expected;
        jobs.complete_job_run_step(&run.run_id, &step).unwrap();
        assert_eq!(
            jobs.get_job_run(&run.run_id).unwrap().unwrap().steps[0].lock_wait_ms,
            expected
        );
        assert_eq!(
            jobs.list_job_runs_filtered(&Default::default()).unwrap()[0].steps[0].lock_wait_ms,
            expected
        );
    }
}

// [ORB-20120] A queued-only cancel and a start decide in the same immediate
// transaction: whichever commits first wins, and the loser writes nothing.
#[test]
fn pending_only_cancel_and_start_never_both_win() {
    use orbit_store::contract::PendingJobRunCancellation;
    use orbit_types::workflow::JobRunStartOutcome;

    let store = Store::open_in_memory().expect("memory store");
    let jobs = JobRuns::shared(store, "ws_a");
    let owner = std::process::id();

    let started = jobs
        .insert_job_run("workspace_auto_pipeline", 1, Utc::now(), None, None)
        .unwrap();
    assert_eq!(
        jobs.mark_job_run_running(&started.run_id, Utc::now(), owner)
            .unwrap(),
        JobRunStartOutcome::Started
    );
    let before = jobs.get_job_run(&started.run_id).unwrap().unwrap();
    assert_eq!(
        jobs.cancel_pending_job_run(&started.run_id, Utc::now())
            .unwrap(),
        PendingJobRunCancellation::NotPending(JobRunState::Running)
    );
    assert_eq!(
        jobs.get_job_run(&started.run_id).unwrap().unwrap(),
        before,
        "a cancel that lost to the start leaves the running run untouched"
    );

    let queued = jobs
        .insert_job_run("workspace_auto_pipeline", 1, Utc::now(), None, None)
        .unwrap();
    assert_eq!(
        jobs.cancel_pending_job_run(&queued.run_id, Utc::now())
            .unwrap(),
        PendingJobRunCancellation::Cancelled
    );
    let cancelled = jobs.get_job_run(&queued.run_id).unwrap().unwrap();
    assert_eq!(cancelled.state, JobRunState::Cancelled);
    assert!(cancelled.finished_at.is_some() && cancelled.started_at.is_none());
    assert!(
        matches!(
            jobs.mark_job_run_running(&queued.run_id, Utc::now(), owner),
            Err(OrbitError::JobRunStartConflict(_))
        ),
        "a start that lost to the cancel gets no execution authority"
    );
    assert_eq!(
        jobs.cancel_pending_job_run("jrun-missing", Utc::now())
            .unwrap(),
        PendingJobRunCancellation::Missing
    );
}

/// Missing provenance prevented deploy analysis. Public store admission must
/// record it, first start must identify the worker, and later writes preserve it.
#[test]
fn job_run_build_tracks_first_start_and_preserves_unknown_history() {
    let store = Store::open_in_memory().unwrap();
    let jobs = JobRuns::shared(store.clone(), "ws_build");
    let run = jobs
        .insert_job_run("build", 1, Utc::now(), None, None)
        .unwrap();
    let build_of =
        |run: &orbit_types::workflow::JobRun| serde_json::to_value(run).unwrap()["build"].clone();
    let current = build_of(&run);
    assert_eq!(
        current["version"],
        env!("CARGO_PKG_VERSION"),
        "new runs must record the executing Orbit build for deployment analysis"
    );
    assert!(current["dirty"].is_boolean());
    assert_eq!(build_of(&jobs.list_job_runs("build").unwrap()[0]), current);

    // Simulate admission by an older build before a worker from this build starts.
    let old = json!({"version":"0.1.0","source_commit":"1111111111111111111111111111111111111111","dirty":false}).to_string();
    store
        .connection()
        .lock()
        .unwrap()
        .execute(
            "UPDATE job_runs SET build_json = ?1 WHERE run_id = ?2",
            rusqlite::params![old, run.run_id],
        )
        .unwrap();
    jobs.mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
        .unwrap();
    assert_eq!(
        build_of(&jobs.get_job_run(&run.run_id).unwrap().unwrap()),
        current
    );
    let mut stale = serde_json::to_value(jobs.get_job_run(&run.run_id).unwrap().unwrap()).unwrap();
    stale.as_object_mut().unwrap().remove("build");
    let stale = serde_json::from_value(stale).unwrap();
    store
        .write(|tx| tx.job_run().put("ws_build", &stale, None))
        .unwrap();
    assert_eq!(
        build_of(&jobs.get_job_run(&run.run_id).unwrap().unwrap()),
        current
    );
    jobs.mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
        .unwrap();
    jobs.finalize_job_run(&run.run_id, JobRunState::Success, Utc::now(), None)
        .unwrap();
    assert_eq!(
        build_of(&jobs.get_job_run(&run.run_id).unwrap().unwrap()),
        current
    );

    // Terminal historical rows stay unknown, even when rewritten by a new binary.
    store
        .connection()
        .lock()
        .unwrap()
        .execute(
            "UPDATE job_runs SET build_json = NULL WHERE run_id = ?1",
            [&run.run_id],
        )
        .unwrap();
    let historical = jobs.get_job_run(&run.run_id).unwrap().unwrap();
    assert!(build_of(&historical).is_null());
    let mut historical = serde_json::to_value(historical).unwrap();
    historical["build"] = current;
    let historical = serde_json::from_value(historical).unwrap();
    store
        .write(|tx| tx.job_run().put("ws_build", &historical, None))
        .unwrap();
    assert!(build_of(&jobs.get_job_run(&run.run_id).unwrap().unwrap()).is_null());
}

/// Initializing and changing a run's state is one transaction: a refused
/// change stores nothing, and a state another writer stored first is changed
/// instead of the supplied one.
#[test]
fn initializing_with_a_change_is_atomic_and_yields_to_a_stored_state() {
    let jobs = JobRuns::shared(Store::open_in_memory().expect("memory store"), "ws_a");
    let run = jobs
        .insert_job_run("task_auto_pipeline", 1, Utc::now(), None, None)
        .unwrap();
    let initial = PipelineState::new(
        run.run_id.clone(),
        run.job_id.clone(),
        json!({"from": "initial"}),
    );

    let refused = jobs.update_or_initialize_run_state(&run.run_id, &initial, &mut |_, state| {
        state.next_step_index = 7;
        Err(OrbitError::InvalidInput("refused".into()))
    });
    assert!(refused.is_err());
    assert_eq!(jobs.read_run_state(&run.run_id).unwrap(), None);

    let mut first = initial.clone();
    first.initial_input = json!({"from": "first writer"});
    assert!(jobs.initialize_run_state(&run.run_id, &first).unwrap());
    let updated = jobs
        .update_or_initialize_run_state(&run.run_id, &initial, &mut |_, state| {
            state.next_step_index = 7;
            Ok(())
        })
        .unwrap();
    assert_eq!(updated, RunStateUpdate::Updated);
    let stored = jobs.read_run_state(&run.run_id).unwrap().unwrap();
    assert_eq!(stored.initial_input, json!({"from": "first writer"}));
    assert_eq!(stored.next_step_index, 7);

    let missing = jobs
        .update_or_initialize_run_state("jrun-missing", &initial, &mut |_, _| Ok(()))
        .unwrap();
    assert_eq!(missing, RunStateUpdate::NotFound);
}
