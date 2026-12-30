//! A drain does not re-admit a task whose own leaf failed at job load or
//! exited before claiming its run because the effective configuration is
//! invalid.

use chrono::{Duration, Utc};
#[cfg(unix)]
use orbit_common::Env;
use orbit_core::app::task;
use orbit_core::runtime::JobRuns;
use orbit_core::runtime::Run;
use orbit_core::test_support::install_substitute_pipeline_worker;
use orbit_store::V2AuditEventInsertParams;
use orbit_store::contract::JobRunStepParams;
use orbit_types::workflow::{
    ChildDispatch, ChildDispatchPhase, JobRunState, JobTargetType, PipelineState,
};
use serde_json::json;

use super::{
    Seed, TaskPriority, classify, isolated, last_pass, readiness_task, running_run, runtime, seed,
};

const LOAD_ERROR: &str = "invalid input: script manifest .orbit/resources/scripts/fixture.yaml: entry 'scripts/missing.mjs' does not resolve to a regular file inside the workspace";

const INVALID_HELIUM_CONFIG: &str = r#"
[workflow]
default_crew = "sol"

[crews.sol]
provider = "codex"
model = "fixture-shared"

[crews.helium]
provider = "antigravity"
model = ""
"#;

const VALID_HELIUM_CONFIG: &str = r#"
[workflow]
default_crew = "sol"

[crews.sol]
provider = "codex"
model = "fixture-shared"

[crews.helium]
provider = "antigravity"
model = "gemini-helium-high"
"#;

const LEAF_JOB_YAML: &str = r#"schemaVersion: 2
kind: Job
metadata:
  name: task_auto_pipeline
spec:
  state: enabled
  kind: workflow
  max_active_runs: 0
  steps:
    - id: noop
      default_input:
        seconds: 1
      spec:
        type: deterministic
        action: sleep
        config: {}
"#;

fn jobs(runtime: &Run) -> std::sync::Arc<JobRuns> {
    orbit_core::runtime::JobRuns::shared(
        runtime.stored().sqlite_store().unwrap(),
        runtime.base().workspace_id().unwrap(),
    )
}

/// A finished `task_auto_pipeline` leaf of `drain` carrying `task_id`.
///
/// Both arms persist the one job-targeted diagnostic the executor writes
/// when a v2 leaf fails. `at_load` leaves no audit activity. Otherwise the
/// leaf also records the `step_started` event a real activity emits before
/// it runs, and the diagnostic covers a long run, which is the shape of a
/// post-step failure.
fn failed_leaf(runtime: &Run, drain: &str, task_id: &str, at_load: bool) -> String {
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
fn record_started_step(runtime: &Run, run_id: &str, step_id: &str) {
    let event_id = format!("step-started-{run_id}");
    let payload = json!({
        "event_id": event_id,
        "ts": Utc::now().to_rfc3339(),
        "run_id": run_id,
        "step_id": step_id,
        "body_kind": "step_started",
    });
    runtime
        .stored()
        .insert_v2_audit_event(&V2AuditEventInsertParams {
            workspace_id: runtime.base().workspace_id().unwrap(),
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
        &runtime,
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

    let readiness =
        orbit_core::unit::workspace_auto::workspace_auto_readiness(&runtime, &[], None, 50, &[])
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

/// Write a minimal enabled `task_auto_pipeline` definition into the fixture's
/// global catalog so `submit_job_run` spawns a supervised detached worker.
fn install_leaf_job_definition(runtime: &Run) {
    let jobs_dir = runtime.base().global_root().join("resources/jobs");
    std::fs::create_dir_all(&jobs_dir).unwrap();
    std::fs::write(jobs_dir.join("task_auto_pipeline.yaml"), LEAF_JOB_YAML).unwrap();
}

/// Submit a real detached `task_auto_pipeline` leaf for `task_id`, wait for
/// its supervisor to reap and settle the worker exit, and link it onto `drain`.
fn submit_supervised_leaf(runtime: &Run, drain: &str, task_id: &str) -> String {
    let invoked = orbit_core::app::run::submit_job_run(
        runtime,
        "task_auto_pipeline",
        json!({ "task_ids": [task_id] }),
        Some("test"),
    )
    .expect("submit leaf");
    let waited = orbit_core::app::run::wait_pipeline_runs(
        runtime,
        std::slice::from_ref(&invoked.run_id),
        30,
        1,
        None,
    )
    .expect("wait for leaf worker observer");
    assert_eq!(waited.results.len(), 1, "{waited:?}");
    let mut state = orbit_core::app::run::read_run_state(runtime.stored(), drain)
        .unwrap()
        .unwrap();
    state.record_child_dispatch(ChildDispatch::submitted(
        invoked.run_id.clone(),
        "task_auto_pipeline".into(),
        "invoke_detached".into(),
        false,
        false,
        Utc::now(),
    ));
    orbit_core::app::run::write_run_state(runtime.stored(), drain, &state).unwrap();
    invoked.run_id
}

/// An interrupted leaf whose terminal dispatch is already settled on `drain`,
/// without a typed `startup_config_failure` record.
fn interrupted_leaf(
    runtime: &Run,
    drain: &str,
    task_id: &str,
    claimed: bool,
    error_code: Option<&str>,
    error_message: &str,
) -> String {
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
    if claimed {
        jobs.mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
            .unwrap();
    }
    let now = Utc::now();
    jobs.complete_job_run_step(
        &run.run_id,
        &JobRunStepParams {
            lock_wait_ms: None,
            step_index: 0,
            target_type: JobTargetType::Job,
            target_id: "task_auto_pipeline".to_string(),
            started_at: now - Duration::milliseconds(50),
            finished_at: now,
            duration_ms: Some(50),
            exit_code: None,
            agent_response_json: None,
            state: JobRunState::Interrupted,
            error_code: error_code.map(str::to_string),
            error_message: Some(error_message.to_string()),
        },
    )
    .unwrap();
    jobs.finalize_job_run(&run.run_id, JobRunState::Interrupted, now, Some(50))
        .unwrap();
    let mut state = orbit_core::app::run::read_run_state(runtime.stored(), drain)
        .unwrap()
        .unwrap();
    let mut dispatch = ChildDispatch::submitted(
        run.run_id.clone(),
        "task_auto_pipeline".into(),
        "invoke_detached".into(),
        false,
        false,
        now,
    );
    dispatch.phase = ChildDispatchPhase::Terminal;
    dispatch.child_status = Some("interrupted".to_string());
    state.record_child_dispatch(dispatch);
    orbit_core::app::run::write_run_state(runtime.stored(), drain, &state).unwrap();
    run.run_id.to_string()
}

/// Reproduces the 19 December Canon drain burst: two admissible backlog tasks
/// whose workers exit before claiming their runs because the effective crew
/// configuration is invalid must each start at most once while that
/// configuration is unchanged, show as held to a readiness reader with a
/// different startup environment, and lift when either config file or the
/// held task changes.
#[cfg(unix)]
#[test]
fn startup_config_failed_worker_holds_two_tasks_until_config_or_task_changes() {
    const TEST: &str = concat!(
        "dispatch_admission::load_failure::",
        "startup_config_failed_worker_holds_two_tasks_until_config_or_task_changes",
    );
    if !isolated(TEST) {
        return;
    }
    let drain_env = orbit_common::test_env::scoped([
        ("CONSTELLATION_DEFAULT_PROVIDER", Some("codex")),
        ("ORBIT_BACKEND", None),
    ]);
    let (_root, runtime, _repo) = runtime();
    let global_root = runtime.base().global_root();
    let workspace_root = runtime.base().shared_root();
    let workspace_config = workspace_root.join("config.toml");
    let original_workspace_config = "# workspace config\n";
    std::fs::write(&workspace_config, original_workspace_config).unwrap();
    let reader_env = Env::from_vars(
        Env::capture()
            .vars()
            .filter(|(key, _)| *key != "CONSTELLATION_DEFAULT_PROVIDER"),
    );
    drop(drain_env);
    let reader = orbit_core::composition::from_resolved_roots(
        &reader_env,
        &global_root,
        &workspace_root,
        &workspace_root,
    )
    .expect("open readiness runtime before configuration becomes invalid");
    let reader =
        orbit_core::runtime::with_host_resource_probe(reader, super::PressureProbe::calm());
    install_leaf_job_definition(&runtime);
    let first = seed(
        &runtime,
        Seed::named("startup config fails a").priority(TaskPriority::High),
    );
    let second = seed(&runtime, Seed::named("startup config fails b"));
    let drain = running_run(
        &runtime,
        "workspace_auto_pipeline",
        json!({"max_active_leaf_runs": 2}),
    );

    // Wave 1 admits both tasks before the workers hit the invalid config.
    let wave = classify(&runtime, &drain);
    assert_eq!(
        wave["loose_task_ids"],
        json!([first.id, second.id]),
        "{wave}"
    );

    // Corrupt the effective crew config, then let each leaf's worker exit 1
    // before claiming its run.
    let global_config = global_root.join("config.toml");
    std::fs::write(&global_config, INVALID_HELIUM_CONFIG).unwrap();
    install_substitute_pipeline_worker(["/bin/sh", "-c", "exit 1"]);

    let leaf_a = submit_supervised_leaf(&runtime, &drain, &first.id);
    let leaf_b = submit_supervised_leaf(&runtime, &drain, &second.id);

    // Both leaves are `interrupted` before claiming and carry the typed
    // startup configuration failure fact (code + fingerprint + error).
    for leaf_id in [&leaf_a, &leaf_b] {
        let run = jobs(&runtime).get_job_run(leaf_id).unwrap().unwrap();
        assert_eq!(run.state, JobRunState::Interrupted, "{run:?}");
        assert_eq!(run.pid, None, "worker exited before claiming: {run:?}");
        assert_eq!(
            run.steps
                .first()
                .and_then(|step| step.error_code.as_deref()),
            Some("worker_startup_config_invalid"),
            "{run:?}"
        );
        let state = orbit_core::app::run::read_run_state(runtime.stored(), leaf_id)
            .unwrap()
            .unwrap();
        let failure = state
            .startup_config_failure
            .as_ref()
            .expect("typed startup_config_failure recorded on run state");
        assert!(!failure.config_fingerprint.is_empty(), "{failure:?}");
        assert!(
            failure.error.contains("[crews.helium].model"),
            "{failure:?}"
        );
    }

    // Repeated passes of the same drain start neither task again while the
    // configuration is unchanged, including after the first pass settles both
    // dispatches to `Terminal` / `interrupted`.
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
                hold["error"]
                    .as_str()
                    .unwrap()
                    .contains("[crews.helium].model"),
                "{pass}"
            );
        }
    }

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
            .is_some_and(|detail| detail.contains("failed at worker startup")
                && detail.contains("[crews.helium].model"))),
        "{recorded:?}"
    );

    // The readiness reader has no provider default. It still reports each
    // hold with the failed leaf and its startup error.
    let readiness =
        orbit_core::unit::workspace_auto::workspace_auto_readiness(&reader, &[], None, 50, &[])
            .expect("readiness");
    for (task, leaf) in [(&first, &leaf_a), (&second, &leaf_b)] {
        let entry = readiness_task(&readiness, &task.id);
        assert_eq!(entry["eligible"], false, "{readiness}");
        assert_eq!(entry["reason"], "leaf_load_failed", "{readiness}");
        let detail = entry["detail"].as_str().expect("hold detail");
        assert!(
            detail.contains(&format!("leaf {leaf} failed at worker startup"))
                && detail.contains("[crews.helium].model"),
            "{entry}"
        );
    }

    // Updating one task after the failure lifts its hold as it does today,
    // while the unedited task stays held.
    task::update_task_as_human(
        &runtime,
        &first.id,
        orbit_core::app::task::TaskUpdateParams {
            title: Some("startup config fails a (updated)".to_string()),
            ..Default::default()
        },
        "fixture operator".into(),
    )
    .unwrap();
    let pass = classify(&runtime, &drain);
    assert_eq!(pass["loose_task_ids"], json!([first.id]), "{pass}");
    let holds = pass["leaf_load_failed_holds"].as_array().unwrap();
    assert_eq!(holds.len(), 1, "{pass}");
    assert_eq!(holds[0]["task_id"], second.id, "{pass}");

    // Repair either config layer independently. Restoring the original
    // workspace bytes restores the hold until the global file is repaired.
    std::fs::write(
        &workspace_config,
        "[crews.helium]\nmodel = \"gemini-helium-high\"\n",
    )
    .unwrap();
    let pass = classify(&runtime, &drain);
    assert_eq!(
        pass["loose_task_ids"],
        json!([first.id, second.id]),
        "{pass}"
    );
    assert_eq!(pass["leaf_load_failed_holds"], json!([]), "{pass}");

    std::fs::write(&workspace_config, original_workspace_config).unwrap();
    let pass = classify(&runtime, &drain);
    assert_eq!(pass["loose_task_ids"], json!([first.id]), "{pass}");
    assert_eq!(
        pass["leaf_load_failed_holds"][0]["task_id"], second.id,
        "{pass}"
    );

    std::fs::write(&global_config, VALID_HELIUM_CONFIG).unwrap();
    let pass = classify(&runtime, &drain);
    assert_eq!(
        pass["loose_task_ids"],
        json!([first.id, second.id]),
        "{pass}"
    );
    assert_eq!(pass["leaf_load_failed_holds"], json!([]), "{pass}");

    let readiness =
        orbit_core::unit::workspace_auto::workspace_auto_readiness(&reader, &[], None, 50, &[])
            .expect("readiness after config fix");
    for task in [&first, &second] {
        let entry = readiness_task(&readiness, &task.id);
        assert_eq!(entry["eligible"], true, "{readiness}");
        assert_eq!(entry["reason"], "ready", "{readiness}");
    }
}

/// Lost workers without a typed startup configuration failure (including a
/// signalled worker during invalid config and a diagnostic whose prose looks
/// like a config error) and upgrade pauses keep ordinary re-admission.
#[cfg(unix)]
#[test]
fn lost_worker_and_upgrade_pause_interrupted_leaves_are_readmitted() {
    const TEST: &str = concat!(
        "dispatch_admission::load_failure::",
        "lost_worker_and_upgrade_pause_interrupted_leaves_are_readmitted",
    );
    if !isolated(TEST) {
        return;
    }
    let (_root, runtime, _repo) = runtime();
    install_leaf_job_definition(&runtime);

    let lost_valid_config = seed(&runtime, Seed::named("lost worker valid config"));
    let lost_signalled = seed(&runtime, Seed::named("lost worker killed by signal"));
    let lost_prose_only = seed(&runtime, Seed::named("lost worker with config prose"));
    let upgrade_paused = seed(&runtime, Seed::named("interrupted by upgrade pause"));
    let drain = running_run(
        &runtime,
        "workspace_auto_pipeline",
        json!({"max_active_leaf_runs": 4}),
    );

    // 1. Worker exits non-zero before claiming while effective config is valid:
    //    not a startup configuration failure.
    install_substitute_pipeline_worker(["/bin/sh", "-c", "exit 1"]);
    let lost_valid_leaf = submit_supervised_leaf(&runtime, &drain, &lost_valid_config.id);
    let lost_valid_run = jobs(&runtime)
        .get_job_run(&lost_valid_leaf)
        .unwrap()
        .unwrap();
    assert_eq!(lost_valid_run.state, JobRunState::Interrupted);
    assert_eq!(
        lost_valid_run
            .steps
            .first()
            .and_then(|step| step.error_code.as_deref()),
        None,
        "{lost_valid_run:?}"
    );
    assert!(
        orbit_core::app::run::read_run_state(runtime.stored(), &lost_valid_leaf)
            .unwrap()
            .unwrap()
            .startup_config_failure
            .is_none()
    );

    // 2. Worker killed by SIGKILL before claiming even while config is invalid:
    //    signalled loss is never classified as a startup configuration failure.
    let global_config = runtime.base().global_root().join("config.toml");
    std::fs::write(&global_config, INVALID_HELIUM_CONFIG).unwrap();
    install_substitute_pipeline_worker(["/bin/sh", "-c", "kill -9 $$"]);
    let signalled_leaf = submit_supervised_leaf(&runtime, &drain, &lost_signalled.id);
    let signalled_run = jobs(&runtime)
        .get_job_run(&signalled_leaf)
        .unwrap()
        .unwrap();
    assert_eq!(signalled_run.state, JobRunState::Interrupted);
    assert_ne!(
        signalled_run
            .steps
            .first()
            .and_then(|step| step.error_code.as_deref()),
        Some("worker_startup_config_invalid"),
        "{signalled_run:?}"
    );
    assert!(
        orbit_core::app::run::read_run_state(runtime.stored(), &signalled_leaf)
            .unwrap()
            .unwrap()
            .startup_config_failure
            .is_none()
    );

    // 3. Interrupted run whose error message mimics config-failure prose but
    //    carries `worker_terminated` and no typed `startup_config_failure`:
    //    must not match message text.
    interrupted_leaf(
        &runtime,
        &drain,
        &lost_prose_only.id,
        false,
        Some("worker_terminated"),
        "invalid input: [crews.helium].model Antigravity CLI does not accept Gemini CLI model id 'gemini-helium-xhigh'",
    );

    // 4. Interrupted run paused for an Orbit upgrade (`upgrade_quiesce`).
    interrupted_leaf(
        &runtime,
        &drain,
        &upgrade_paused.id,
        true,
        Some("upgrade_quiesce"),
        "paused for Orbit upgrade",
    );

    let pass = classify(&runtime, &drain);
    let admitted: Vec<&str> = pass["loose_task_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap())
        .collect();
    for task in [
        &lost_valid_config,
        &lost_signalled,
        &lost_prose_only,
        &upgrade_paused,
    ] {
        assert!(
            admitted.contains(&task.id.as_str()),
            "expected {} to be re-admitted: {pass}",
            task.id
        );
    }
    assert_eq!(pass["leaf_load_failed_holds"], json!([]), "{pass}");

    let readiness =
        orbit_core::unit::workspace_auto::workspace_auto_readiness(&runtime, &[], None, 50, &[])
            .expect("readiness");
    for task in [
        &lost_valid_config,
        &lost_signalled,
        &lost_prose_only,
        &upgrade_paused,
    ] {
        let entry = readiness_task(&readiness, &task.id);
        assert_eq!(entry["eligible"], true, "{readiness}");
        assert_eq!(entry["reason"], "ready", "{readiness}");
    }
}
