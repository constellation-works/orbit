//! A drain does not re-admit a task whose own leaf failed at job load.

use chrono::{Duration, Utc};
use orbit_core::app::task;
use orbit_core::runtime::JobRuns;
use orbit_core::runtime::OrbitRuntime;
use orbit_store::V2AuditEventInsertParams;
use orbit_store::contract::JobRunStepParams;
use orbit_types::workflow::{ChildDispatch, JobRunState, JobTargetType, PipelineState};
use serde_json::json;

use super::{
    Seed, TaskPriority, classify, isolated, last_pass, readiness_task, running_run, runtime, seed,
};

const LOAD_ERROR: &str = "invalid input: script manifest .orbit/resources/scripts/fixture.yaml: entry 'scripts/missing.mjs' does not resolve to a regular file inside the workspace";

fn jobs(runtime: &OrbitRuntime) -> std::sync::Arc<JobRuns> {
    orbit_core::runtime::JobRuns::shared(
        runtime.sqlite_store().unwrap(),
        runtime.workspace_id().unwrap(),
    )
}

/// A finished `task_auto_pipeline` leaf of `drain` carrying `task_id`.
///
/// Both arms persist the one job-targeted diagnostic the executor writes
/// when a v2 leaf fails. `at_load` leaves no audit activity. Otherwise the
/// leaf also records the `step_started` event a real activity emits before
/// it runs, and the diagnostic covers a long run, which is the shape of a
/// post-step failure.
fn failed_leaf(runtime: &OrbitRuntime, drain: &str, task_id: &str, at_load: bool) -> String {
    let jobs = jobs(runtime);
    let run = jobs
        .insert_job_run(
            "task_auto_pipeline",
            1,
            Utc::now(),
            Some(json!({ "task_ids": [task_id] })),
            None,
        )
        .unwrap();
    orbit_core::app::run::write_run_state(
        runtime.stored(),
        &run.run_id,
        &PipelineState::new(run.run_id.clone(), run.job_id.clone(), json!({})),
    )
    .unwrap();
    jobs.mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
        .unwrap();
    let now = Utc::now();
    // A load failure is a few milliseconds. A leaf that reached `commit` and
    // then failed through its gate child runs for minutes, and still persists
    // only this diagnostic.
    let duration_ms: u64 = if at_load { 15 } else { 702_651 };
    let error = if at_load {
        Some(LOAD_ERROR.to_string())
    } else {
        Some("gate child failed at commit".to_string())
    };
    jobs.complete_job_run_step(
        &run.run_id,
        &JobRunStepParams {
            lock_wait_ms: None,
            step_index: 0,
            target_type: JobTargetType::Job,
            target_id: "task_auto_pipeline".to_string(),
            started_at: now - Duration::milliseconds(i64::try_from(duration_ms).unwrap()),
            finished_at: now,
            duration_ms: Some(duration_ms),
            exit_code: None,
            agent_response_json: None,
            state: JobRunState::Failed,
            error_code: at_load.then(|| "invalid_input".to_string()),
            error_message: error,
        },
    )
    .unwrap();
    jobs.finalize_job_run(&run.run_id, JobRunState::Failed, now, Some(duration_ms))
        .unwrap();
    if !at_load {
        record_started_step(runtime, &run.run_id, "commit");
    }
    let mut state = orbit_core::app::run::read_run_state(runtime.stored(), drain)
        .unwrap()
        .unwrap();
    state.record_child_dispatch(ChildDispatch::submitted(
        run.run_id.clone(),
        "task_auto_pipeline".into(),
        "invoke_detached".into(),
        false,
        false,
        now,
    ));
    orbit_core::app::run::write_run_state(runtime.stored(), drain, &state).unwrap();
    run.run_id.to_string()
}

/// The audit event the executor emits before an activity runs.
fn record_started_step(runtime: &OrbitRuntime, run_id: &str, step_id: &str) {
    let event_id = format!("step-started-{run_id}");
    let payload = json!({
        "event_id": event_id,
        "ts": Utc::now().to_rfc3339(),
        "run_id": run_id,
        "step_id": step_id,
        "body_kind": "step_started",
    });
    runtime
        .insert_v2_audit_event(&V2AuditEventInsertParams {
            workspace_id: runtime.workspace_id().unwrap(),
            event_id,
            source: "v2_envelope".into(),
            schema_version: 1,
            event_type: "step.started".into(),
            ts: Utc::now(),
            run_id: run_id.to_string(),
            agent_identity: "fixture".into(),
            parent_event_id: None,
            workspace_path: None,
            payload_json: payload.to_string(),
        })
        .unwrap();
}

#[test]
fn a_load_failed_leaf_is_not_readmitted_by_the_same_drain() {
    const TEST: &str =
        "dispatch_admission::load_failure::a_load_failed_leaf_is_not_readmitted_by_the_same_drain";
    if !isolated(TEST) {
        return;
    }
    let (_root, runtime, _repo) = runtime();
    let first = seed(&runtime, Seed::named("load fails a"));
    let second = seed(&runtime, Seed::named("load fails b"));
    let drain = running_run(&runtime, "workspace_auto_pipeline", json!({}));

    // Before any leaf runs, the drain admits both tasks: this is the wave
    // whose leaves then fail at load.
    let wave = classify(&runtime, &drain);
    assert_eq!(
        wave["loose_task_ids"],
        json!([first.id, second.id]),
        "{wave}"
    );
    let leaf_a = failed_leaf(&runtime, &drain, &first.id, true);
    let leaf_b = failed_leaf(&runtime, &drain, &second.id, true);

    // Repeated passes of the same drain dispatch neither task again: on
    // the base each pass re-dispatched both (44 times per task in the
    // incident window).
    for _ in 0..3 {
        let pass = classify(&runtime, &drain);
        assert_eq!(pass["loose_task_ids"], json!([]), "{pass}");
        assert_eq!(pass["has_leaves"], false, "{pass}");
        let holds = pass["leaf_load_failed_holds"].as_array().unwrap();
        assert_eq!(holds.len(), 2, "{pass}");
        for (task, leaf) in [(&first, &leaf_a), (&second, &leaf_b)] {
            let hold = holds
                .iter()
                .find(|hold| hold["task_id"] == task.id)
                .unwrap_or_else(|| panic!("hold for {}: {pass}", task.id));
            assert_eq!(hold["leaf_run_id"], leaf.as_str(), "{pass}");
            assert!(
                hold["error"].as_str().unwrap().contains("does not resolve"),
                "{pass}"
            );
        }
    }
    // The durable pass record names the held tasks and the load error.
    let recorded = last_pass(&runtime, &drain);
    let held: Vec<_> = recorded
        .deferred
        .iter()
        .filter(|entry| entry.reason.as_deref() == Some("leaf_load_failed"))
        .collect();
    assert_eq!(held.len(), 2, "{recorded:?}");
    assert!(
        held.iter().all(|entry| entry
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("failed at job load")
                && detail.contains("does not resolve"))),
        "{recorded:?}"
    );

    // A task that changes after its leaf failed is admitted again.
    task::update_task_as_human(
        runtime.run(),
        &first.id,
        orbit_core::app::task::TaskUpdateParams {
            title: Some("load fails a (retried)".to_string()),
            ..Default::default()
        },
        "fixture operator".into(),
    )
    .unwrap();
    let pass = classify(&runtime, &drain);
    assert_eq!(pass["loose_task_ids"], json!([first.id]), "{pass}");
    assert_eq!(
        pass["leaf_load_failed_holds"].as_array().unwrap().len(),
        1,
        "{pass}"
    );

    // A new drain has no load-failure history of its own and admits both.
    let fresh = running_run(&runtime, "workspace_auto_pipeline", json!({}));
    let pass = classify(&runtime, &fresh);
    assert!(
        pass["loose_task_ids"]
            .as_array()
            .unwrap()
            .iter()
            .any(|id| id == &second.id),
        "{pass}"
    );
}

#[test]
fn a_leaf_that_started_steps_is_readmitted_by_the_same_drain() {
    const TEST: &str = "dispatch_admission::load_failure::a_leaf_that_started_steps_is_readmitted_by_the_same_drain";
    if !isolated(TEST) {
        return;
    }
    let (_root, runtime, _repo) = runtime();
    let task = seed(&runtime, Seed::named("started then failed"));
    let drain = running_run(&runtime, "workspace_auto_pipeline", json!({}));
    let leaf = failed_leaf(&runtime, &drain, &task.id, false);
    let stored = jobs(&runtime).get_job_run(&leaf).unwrap().unwrap();
    assert!(
        matches!(
            stored.steps.as_slice(),
            [step]
                if step.target_type == JobTargetType::Job
                    && step.target_id == "task_auto_pipeline"
                    && step.duration_ms.is_some_and(|duration| duration > 60_000)
        ),
        "post-step fixture must use the executor's failure step: {:?}",
        stored.steps
    );

    let pass = classify(&runtime, &drain);
    assert_eq!(pass["loose_task_ids"], json!([task.id]), "{pass}");
    assert_eq!(pass["leaf_load_failed_holds"], json!([]), "{pass}");
    let recorded = last_pass(&runtime, &drain);
    assert!(
        recorded
            .deferred
            .iter()
            .all(|entry| entry.reason.as_deref() != Some("leaf_load_failed")),
        "{recorded:?}"
    );
}

/// Readiness used to call the held task `ready` and give it a projected slot.
/// The drain pass already holds it, so the task behind it looked saturated.
#[test]
fn readiness_reports_a_load_failed_leaf_as_held_not_ready() {
    const TEST: &str =
        "dispatch_admission::load_failure::readiness_reports_a_load_failed_leaf_as_held_not_ready";
    if !isolated(TEST) {
        return;
    }
    let (_root, runtime, _repo) = runtime();
    let held = seed(
        &runtime,
        Seed::named("load fails held").priority(TaskPriority::High),
    );
    let next = seed(&runtime, Seed::named("starts once the hold is visible"));
    // One slot: a held task reported as ready would leave `next` saturated.
    let drain = running_run(
        &runtime,
        "workspace_auto_pipeline",
        json!({"max_active_leaf_runs": 1}),
    );
    let leaf = failed_leaf(&runtime, &drain, &held.id, true);

    let readiness = orbit_core::unit::workspace_auto::workspace_auto_readiness(
        runtime.run(),
        &[],
        None,
        50,
        &[],
    )
    .expect("readiness");
    let held_entry = readiness_task(&readiness, &held.id);
    assert_eq!(held_entry["eligible"], false, "{readiness}");
    assert_eq!(held_entry["reason"], "leaf_load_failed", "{readiness}");
    let detail = held_entry["detail"].as_str().expect("hold detail");
    assert!(
        detail.contains(&format!("leaf {leaf} failed at job load"))
            && detail.contains("does not resolve"),
        "{held_entry}"
    );
    let next_entry = readiness_task(&readiness, &next.id);
    assert_eq!(next_entry["eligible"], true, "{readiness}");
    assert_eq!(next_entry["reason"], "ready", "{readiness}");
}
