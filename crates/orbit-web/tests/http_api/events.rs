//! `GET /api/events/stream`: workspace change notices over SSE. The server is
//! a separate process, so every write below, made through this test's own
//! runtime as the CLI makes it, is another process's write to the server.

use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::test_support::fixture_store;
use orbit_types::task::TaskStatus;
use orbit_types::workflow::{ActivityCrewDraw, FINAL_RECOVERY_CREWS_KEY, PipelineState};
use orbit_types::workflow::{JobRun, JobRunState};
use reqwest::blocking::Response;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::time::{Duration, Instant};

use super::support::{Fixture, Server, isolated, json_ok};

const WS: &str = "?workspace=ws_http_fixture";

/// Bounds every stream read: a notice is due within one scan interval.
const STREAM_TIMEOUT: Duration = Duration::from_secs(60);

fn open(server: &Server, last_event_id: Option<&str>) -> BufReader<Response> {
    let mut request = server
        .request("GET", &format!("/api/events/stream{WS}"))
        .header("accept-encoding", "gzip")
        .timeout(STREAM_TIMEOUT);
    if let Some(id) = last_event_id {
        request = request.header("last-event-id", id);
    }
    let response = request.send().unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    assert!(
        response.headers().get("content-encoding").is_none(),
        "SSE is never compressed, so each notice arrives as it is sent"
    );
    BufReader::new(response)
}

/// The next notice and its event id, skipping `retry:` and comment frames.
fn next_notice(reader: &mut BufReader<Response>) -> (String, Value) {
    let mut id: Option<String> = None;
    let mut data: Option<String> = None;
    loop {
        let mut line = String::new();
        assert!(
            reader
                .read_line(&mut line)
                .expect("SSE line within timeout")
                > 0,
            "SSE stream ended before a notice"
        );
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            if let Some(data) = data.take() {
                let id = id.take().expect("every notice carries an event id");
                return (id, serde_json::from_str(&data).expect("notice is JSON"));
            }
            continue;
        }
        if let Some(value) = line.strip_prefix("id: ") {
            id = Some(value.to_owned());
        } else if let Some(value) = line.strip_prefix("data: ") {
            data = Some(value.to_owned());
        }
    }
}

/// Read notices until one matches; returns it with its id and every notice read.
fn await_notice(
    reader: &mut BufReader<Response>,
    what: &str,
    matches: impl Fn(&Value) -> bool,
) -> (String, Value, Vec<Value>) {
    let mut seen = Vec::new();
    loop {
        let (id, notice) = next_notice(reader);
        seen.push(notice.clone());
        if matches(&notice) {
            return (id, notice, seen);
        }
        assert!(seen.len() < 200, "no {what} notice among {seen:?}");
    }
}

fn kind(notice: &Value) -> &str {
    notice["kind"].as_str().unwrap_or_default()
}

fn set_status(fixture: &Fixture, id: &str, status: TaskStatus) {
    task::update_task_as_human(
        &fixture.runtime,
        id,
        TaskUpdateParams {
            status: Some(status),
            ..TaskUpdateParams::default()
        },
        "test operator".into(),
    )
    .unwrap();
}

fn drain_run(fixture: &Fixture, state: JobRunState, task: &str) -> JobRun {
    // Save once with the input already set: seeding first and saving again
    // would let a change-stream scan observe the intermediate run with no
    // task_id and emit a `run` notice naming no task.
    let now = chrono::Utc::now();
    let run = JobRun {
        build: None,
        run_id: "jrun-events-drain".into(),
        job_id: "workspace_auto_pipeline".into(),
        attempt: 1,
        state,
        scheduled_at: now,
        created_at: now,
        started_at: (state != JobRunState::Pending).then_some(now),
        finished_at: state.is_terminal().then_some(now),
        duration_ms: None,
        pid: None,
        pid_start_time: None,
        input: Some(json!({"task_id": task})),
        retry_source_run_id: None,
        knowledge_metrics: None,
        resolved_crew: None,
        crew_model: None,
        steps: Vec::new(),
        executed_on: None,
    };
    fixture.save_run(&run);
    run
}

#[test]
fn change_stream_notices_other_process_writes_and_resumes_after_reconnect() {
    isolated(
        "events::change_stream_notices_other_process_writes_and_resumes_after_reconnect",
        || {
            let fixture = Fixture::new();
            let task = task::add_task(
                &fixture.runtime,
                TaskAddParams {
                    title: "Watched task".into(),
                    description: "Changes from outside the server.".into(),
                    status: Some(TaskStatus::Backlog),
                    ..TaskAddParams::default()
                },
            )
            .unwrap();
            let server = fixture.server_with_envs(
                false,
                &[
                    ("ORBIT_TEST_EVENTS_SCAN_INTERVAL_MS", "75".as_ref()),
                    (
                        "ORBIT_TEST_EVENTS_HOST_RESOURCES_INTERVAL_MS",
                        "75".as_ref(),
                    ),
                    ("ORBIT_TEST_EVENTS_DRAIN_RECHECK_INTERVAL_MS", "75".as_ref()),
                ],
            );
            let mut stream = open(&server, None);

            // Connect: the drain phase, then the host sample, both level state.
            let (_, drain, _) = await_notice(&mut stream, "drain", |n| kind(n) == "drain");
            assert_eq!(drain["phase"], "idle", "{drain}");
            let (_, host, _) = await_notice(&mut stream, "host.resources", |n| {
                kind(n) == "host.resources"
            });
            assert!(host["resources"]["thresholds"].is_object(), "{host}");

            // A task status change from this process: its task notice, and
            // locks, since an in-progress task holds its files.
            set_status(&fixture, &task.id, TaskStatus::InProgress);
            let (_, changed, seen) = await_notice(&mut stream, "task", |n| {
                kind(n) == "task" && n["id"] == task.id.as_str()
            });
            assert_eq!(changed["status"], "in-progress", "{changed}");
            assert!(changed["updated_at"].is_string(), "{changed}");
            if !seen.iter().any(|n| kind(n) == "locks") {
                await_notice(&mut stream, "locks", |n| kind(n) == "locks");
            }

            // A drain starting is a run notice and a drain phase change.
            let run = drain_run(&fixture, JobRunState::Running, &task.id);
            let (_, started, seen) = await_notice(&mut stream, "run", |n| {
                kind(n) == "run" && n["id"] == run.run_id.as_str()
            });
            assert_eq!(started["state"], "running", "{started}");
            assert_eq!(started["task_id"], task.id.as_str(), "{started}");
            let draining = |n: &Value| kind(n) == "drain" && n["phase"] == "draining";
            if !seen.iter().any(draining) {
                await_notice(&mut stream, "draining", draining);
            }
            drain_run(&fixture, JobRunState::Success, &task.id);
            let (_, finished, seen) = await_notice(&mut stream, "run success", |n| {
                kind(n) == "run" && n["state"] == "success"
            });
            assert_eq!(finished["id"], run.run_id.as_str());
            let idle = |n: &Value| kind(n) == "drain" && n["phase"] == "idle";
            if !seen.iter().any(idle) {
                await_notice(&mut stream, "idle", idle);
            }

            // Inline recovery changes the task decoration while its delivery
            // run stays running and the task record is untouched.
            let mut recovery_run = fixture.seed_run(
                "jrun-events-recovery",
                "task_pr_pipeline",
                JobRunState::Running,
            );
            let mut state = orbit_types::workflow::PipelineState::new(
                recovery_run.run_id.clone(),
                recovery_run.job_id.clone(),
                json!({"task_id": task.id}),
            );
            orbit_core::app::run::write_run_state(
                fixture.runtime.stored(),
                &recovery_run.run_id,
                &state,
            )
            .unwrap();
            await_notice(&mut stream, "delivery before recovery", |n| {
                kind(n) == "run" && n["id"] == recovery_run.run_id.as_str()
            });
            state.final_recovery = Some(
                serde_json::from_value(json!({
                    "key": {"run_id": recovery_run.run_id, "attempt": 1},
                    "failed_step_id": "implement_bundle", "task_id": task.id,
                    "admitted_at": chrono::Utc::now()
                }))
                .unwrap(),
            );
            orbit_core::app::run::write_run_state(
                fixture.runtime.stored(),
                &recovery_run.run_id,
                &state,
            )
            .unwrap();
            await_notice(&mut stream, "recovery started", |n| {
                kind(n) == "task" && n["id"] == task.id.as_str()
            });
            state.final_recovery.as_mut().unwrap().decision =
                Some(orbit_types::workflow::FinalRecoveryDecision::Resume {
                    step_id: "implement_bundle".into(),
                    rationale: "Continue repaired work".into(),
                });
            orbit_core::app::run::write_run_state(
                fixture.runtime.stored(),
                &recovery_run.run_id,
                &state,
            )
            .unwrap();
            await_notice(&mut stream, "recovery ended", |n| {
                kind(n) == "task" && n["id"] == task.id.as_str()
            });
            recovery_run.state = JobRunState::Success;
            fixture.save_run(&recovery_run);
            await_notice(&mut stream, "delivery after recovery", |n| {
                kind(n) == "run"
                    && n["id"] == recovery_run.run_id.as_str()
                    && n["state"] == "success"
            });

            // A remote pull's capability row is not a local run. Its arrival
            // and expiry must invalidate readiness even while phase stays idle.
            for age in [0, 601] {
                fixture
                    .runtime
                    .stored()
                    .stores()
                    .tasks()
                    .record_executor_census(&fixture_store::contract::ExecutorCensusEntry {
                        machine_id: "hm_remote_mac".into(),
                        capability: fixture_store::contract::ExecutorCapability {
                            os: Some(orbit_types::task::HostOs::Macos),
                            ..Default::default()
                        },
                        run_id: "remote-mac-drain".into(),
                        seen_at: chrono::Utc::now() - chrono::Duration::seconds(age),
                    })
                    .unwrap();
                if age != 0 {
                    let connection = rusqlite::Connection::open(
                        fixture.runtime.base().global_root().join("orbit.db"),
                    )
                    .unwrap();
                    connection.execute("UPDATE executor_census SET seen_at = ?1 WHERE workspace_id = ?2 AND machine_id = 'hm_remote_mac'",
                        rusqlite::params![
                            (chrono::Utc::now() - chrono::Duration::seconds(age)).to_rfc3339(),
                             fixture.runtime.base().workspace_id().unwrap()
                        ]).unwrap();
                }
                let (_, changed, _) =
                    await_notice(&mut stream, "remote executor", |n| kind(n) == "drain");
                assert_eq!(
                    changed["phase"], "idle",
                    "executor change invalidates readiness independently of local phase"
                );
            }

            // Disconnected, nothing reaches the client. Resuming from the last
            // id it saw replays what it missed.
            let (last_id, _, _) = await_notice(&mut stream, "any", |_| true);
            drop(stream);
            set_status(&fixture, &task.id, TaskStatus::Review);
            let mut resumed = open(&server, Some(&last_id));
            let (_, missed, seen) = await_notice(&mut resumed, "missed task", |n| {
                kind(n) == "task" && n["id"] == task.id.as_str()
            });
            assert_eq!(
                missed["status"], "review",
                "the replay is the current state"
            );
            assert!(
                !seen.iter().any(|n| kind(n) == "resync"),
                "a recent id resumes without a resync: {seen:?}"
            );
            drop(resumed);

            // An id the server cannot place gets a resync instead.
            let future = (chrono::Utc::now() + chrono::Duration::days(1))
                .timestamp_millis()
                .to_string();
            for id in ["not-an-id", future.as_str(), "-8334601228800000"] {
                let mut unknown = open(&server, Some(id));
                let (_, resync, _) = await_notice(&mut unknown, "resync", |n| kind(n) == "resync");
                assert_eq!(resync["reason"], "unknown_event_id", "{id}: {resync}");
            }
        },
    );
}

/// The list page and each change-stream scan call `active_task_triage_map`.
/// ORB-20709 read every active run's pipeline state on that path (no test
/// covered the cost). One page must be one exact batch read. A checkpoint the
/// single-run read would reject must neither bind the run from its submitted
/// input nor fail the page: triage is decoration (ORB-20745).
#[test]
fn active_triage_scan_reads_run_state_once_and_skips_a_bad_checkpoint() {
    isolated(
        "events::active_triage_scan_reads_run_state_once_and_skips_a_bad_checkpoint",
        || {
            let fixture = Fixture::new();
            let task = task::add_task(
                &fixture.runtime,
                TaskAddParams {
                    title: "Watched task".into(),
                    description: "Triage reads are batched.".into(),
                    status: Some(TaskStatus::Backlog),
                    ..TaskAddParams::default()
                },
            )
            .unwrap();
            let mut expected = Vec::new();
            for index in 0..3 {
                let run_id = format!("jrun-triage-batch-{index}");
                let mut run = fixture.seed_run(
                    &run_id,
                    "blocked_task_recovery_pipeline",
                    JobRunState::Running,
                );
                run.input = Some(json!({"task_id": task.id}));
                fixture.save_run(&run);
                let mut state = PipelineState::new(
                    run_id.clone(),
                    run.job_id.clone(),
                    run.input.clone().unwrap(),
                );
                state.activity_crew_draws.insert(
                    FINAL_RECOVERY_CREWS_KEY.into(),
                    ActivityCrewDraw {
                        crew: "recoverer".into(),
                        source: "fixture".into(),
                        eligible_pool: vec![],
                        auto_effort: None,
                    },
                );
                state.step_states.insert(0, JobRunState::Success);
                state.step_outputs.insert(
                    0,
                    json!({"proceed": true, "recovery": {"task_id": task.id}}),
                );
                orbit_core::app::run::write_run_state(fixture.runtime.stored(), &run_id, &state)
                    .unwrap();
                expected.push(json!({"run_id": run_id, "crew": "recoverer"}));
            }
            let server = fixture.counted_run_state_server();
            let list_path = "/api/tasks?workspace=ws_http_fixture";
            let detail_path = format!("/api/tasks/{}?workspace=ws_http_fixture", task.id);

            let before = fixture.run_state_trace().len();
            let page = json_ok(server.get(list_path));
            let list_reads = &fixture.run_state_trace()[before..];
            assert_eq!(
                list_reads.len(),
                1,
                "ORB-20709 read each active run's pipeline state; one list page must be one batch read: {list_reads:?}"
            );
            assert_eq!(list_reads[0]["span"]["name"], "read_job_run_states_exact");
            assert_eq!(
                span_run_count(&list_reads[0]),
                3,
                "the batch covers every active run, not one query per run: {list_reads:?}"
            );
            let row = page["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == task.id.as_str())
                .unwrap();
            assert_eq!(row["active_triage"], json!(expected), "list bindings");

            let before = fixture.run_state_trace().len();
            let detail = json_ok(server.get(&detail_path));
            let detail_reads = &fixture.run_state_trace()[before..];
            assert_eq!(
                detail_reads.len(),
                1,
                "one detail read is one batch read: {detail_reads:?}"
            );
            assert_eq!(span_run_count(&detail_reads[0]), 3);
            assert_eq!(detail["active_triage"], json!(expected), "detail bindings");

            // ORB-21825: a list bundling that detail scanned the active runs
            // once for its rows and again for the detail. The detail borrows
            // the page's bindings, so the bundled request is one batch read.
            let before = fixture.run_state_trace().len();
            let bundled = json_ok(server.get(&format!("{list_path}&detail={}", task.id)));
            let bundled_reads = &fixture.run_state_trace()[before..];
            assert_eq!(
                bundled_reads.len(),
                1,
                "a bundled detail reuses the page's active-run read: {bundled_reads:?}"
            );
            assert_eq!(
                bundled["detail"]["active_triage"],
                json!(expected),
                "bundled detail bindings"
            );

            let connection = rusqlite::Connection::open(fixture.global.join("orbit.db")).unwrap();
            assert_eq!(
                connection
                    .execute(
                        "UPDATE job_run_states SET pipeline_state_json = '{' \
                         WHERE run_id = 'jrun-triage-batch-0'",
                        [],
                    )
                    .unwrap(),
                1
            );
            // The unreadable checkpoint leaves the page and the detail readable
            // and binds nothing: the run is not bound from its submitted input.
            let page = json_ok(server.get(list_path));
            let row = page["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == task.id.as_str())
                .unwrap();
            assert!(
                row["active_triage"].is_null(),
                "list must not bind a bad checkpoint from submitted input: {row}"
            );
            let detail = json_ok(server.get(&detail_path));
            assert!(
                detail["active_triage"].is_null(),
                "detail must not bind a bad checkpoint from submitted input: {detail}"
            );
        },
    );
}

fn span_run_count(event: &Value) -> u64 {
    event["fields"]["run_count"]
        .as_u64()
        .or_else(|| event["span"]["run_count"].as_u64())
        .unwrap_or_else(|| panic!("run_count missing from {event}"))
}

#[test]
fn change_streams_are_capped_and_close_on_shutdown() {
    isolated(
        "events::change_streams_are_capped_and_close_on_shutdown",
        || {
            let fixture = Fixture::new();
            let mut server = fixture.server(false);
            let mut streams = Vec::new();
            let refused = loop {
                let response = server
                    .request("GET", &format!("/api/events/stream{WS}"))
                    .timeout(STREAM_TIMEOUT)
                    .send()
                    .unwrap();
                if response.status() != 200 {
                    break response;
                }
                streams.push(BufReader::new(response));
                assert!(streams.len() <= 64, "the stream count must be capped");
            };
            assert!(!streams.is_empty(), "the cap admits streams");
            assert_eq!(refused.status(), 503);
            assert_eq!(refused.headers()["retry-after"], "5");

            // Each open stream closes itself on SIGTERM, so the server exits well
            // before its bounded graceful-drain deadline would cut them off.
            let started = Instant::now();
            assert!(server.terminate().success());
            assert!(
                started.elapsed() < Duration::from_secs(8),
                "open change streams held shutdown for {:?}",
                started.elapsed()
            );
            for mut stream in streams {
                let mut rest = String::new();
                while stream.read_line(&mut rest).is_ok_and(|read| read > 0) {}
            }
        },
    );
}
