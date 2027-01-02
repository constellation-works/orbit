use chrono::{DateTime, Duration, Utc};
use orbit_core::app::auto_task::AutoTaskAddParams;
use orbit_core::test_support::fixture_store::contract::{
    RoutineBreakerEvent, RoutineBreakerRecord, RoutineBreakerState, RoutineFireIntentParams,
    RoutineFireState,
};
use orbit_types::task::{TaskPriority, TaskStatus, TaskType};
use orbit_types::workflow::automation::members::{
    MemberAssessment, MemberAttempt, MemberState, StateMember, StateTriggerKind,
};
use orbit_types::workflow::automation::{AutomationState, SourceRevision};
use orbit_types::workflow::{
    AutoTaskSchedule, AutoTaskTemplate, DedupePolicy, JobRunState, JobRunTrigger, PipelineState,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;

use super::support::{Fixture, isolated, json_ok};

/// Poll `read` until `ready` holds or the routine health freshness bound (5 s)
/// plus margin passes, then return the last read. A job run starting or
/// finishing no longer invalidates the memo at once: the previous body is
/// served while one background recompute replaces it.
fn within_routine_freshness(read: impl Fn() -> Value, ready: impl Fn(&Value) -> bool) -> Value {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let value = read();
        if ready(&value) || std::time::Instant::now() >= deadline {
            return value;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

fn state(fixture: &Fixture, kind: &str, name: &str) -> AutomationState {
    let revision = SourceRevision {
        commit: "a".repeat(40),
        tree: "b".repeat(40),
    };
    AutomationState {
        consumer: orbit_core::app::automation::consumer_key(fixture.runtime.stored(), kind, name)
            .unwrap(),
        epoch: "retained-definition".into(),
        repository: "fixture".into(),
        branch: "agent-main".into(),
        generation: 1,
        baseline: revision.clone(),
        observed: revision.clone(),
        covered: revision,
        trigger: None,
        members: None,
        active: None,
        stall: None,
        pending: vec![],
        pending_commits: vec![],
        waived: vec![],
        excluded: vec![],
        unresolved: BTreeMap::new(),
        associations: BTreeMap::new(),
        lookup_retries: Default::default(),
        risk_classifications: Default::default(),
        security_lookahead: None,
    }
}

// Seed retained historical state directly; normal commits require the receipts
// that created its assessments. The HTTP reader must neither rewrite nor ship it.
fn seed(fixture: &Fixture, state: &AutomationState) {
    let encoded = serde_json::to_string(state).unwrap();
    fixture.runtime.stored().sqlite_store().unwrap().with_transaction(|tx| {
        tx.connection().execute(
            "INSERT INTO automation_consumers (consumer, generation, state_json) VALUES (?1, 1, ?2)",
            [state.consumer.as_str(), encoded.as_str()],
        ).map_err(|error| orbit_common::OrbitError::Store(error.to_string()))?;
        Ok(())
    }).unwrap();
}

#[test]
fn automation_lists_bound_inventories_and_full_state_is_explicit_and_scoped() {
    isolated(
        "automation::automation_lists_bound_inventories_and_full_state_is_explicit_and_scoped",
        || {
            let fixture = Fixture::new();
            fixture.job("task_pilot_pipeline");
            let routines = fixture.work.join("routines");
            fs::create_dir_all(&routines).unwrap();
            fs::write(routines.join("pilot.yaml"), format!(
            "schemaVersion: 1\nname: pilot\nenabled: false\ntarget: job:task_pilot_pipeline\ntrigger:\n  state:\n    kind: preparation_eligible\n    owner_machine: {}\n    branch: agent-main\n    debounce_minutes: 2\n    max_wait_minutes: 10\n    max_items: 50\n    retries: 1\n    deadline_minutes: 90\n",
            fixture.runtime.stored().automation_machine_identity().unwrap()
        )).unwrap();
            let mut routine = state(&fixture, "routine", "pilot");
            let now = Utc::now();
            let mut members = MemberState::default();
            for i in 0..1000 {
                let key = format!("member-{i:04}");
                let member = StateMember {
                    key: key.clone(),
                    task_ids: vec![key.clone()],
                    fingerprint: "input".into(),
                    source: routine.baseline.clone(),
                    evidence: json!({"material": "x".repeat(512)}),
                    first_seen: now,
                    changed_at: now,
                    crew: None,
                };
                members.pending.insert(key.clone(), member.clone());
                members
                    .withheld
                    .insert(key.clone(), format!("Waiting for dependency {i}"));
                if i < 500 {
                    members.assessed.insert(
                        key.clone(),
                        MemberAssessment {
                            input_fingerprint: "input".into(),
                            resulting_fingerprint: if i < 250 { "input" } else { "stale" }.into(),
                            ready: i % 2 == 0,
                            receipt_id: format!("receipt-{i}"),
                        },
                    );
                }
                let attempt = MemberAttempt {
                    consumer: routine.consumer.clone(),
                    kind: StateTriggerKind::PreparationEligible,
                    id: format!("attempt-{i}"),
                    member,
                    members: vec![],
                    attempt: 1,
                    max_attempts: 2,
                    deadline: now + Duration::hours(1),
                    retry_after: now,
                    action_key: format!("action-{i}"),
                    action_id: None,
                    exhausted: i < 200,
                };
                if i < 200 {
                    members.failed.insert(key, attempt.clone());
                }
                if i == 999 {
                    members.active = Some(attempt);
                }
            }
            // Assessments absent from pending remain fresh; stale overlapping ones do not.
            members.pending.remove("member-0499");
            members.scan_after = Some("member-0999".into());
            routine.members = Some(members);
            seed(&fixture, &routine);

            orbit_core::app::auto_task::auto_task_add(
                &fixture.runtime,
                AutoTaskAddParams {
                    name: "review".into(),
                    description: "delivery diagnostic fixture".into(),
                    schedule: serde_json::from_value::<AutoTaskSchedule>(
                        json!({"deliveries_landed": {
                            "branch": "agent-main", "threshold": 1, "max_wait_minutes": 10,
                            "coverage": "landed_code_review_v1", "max_items": 50, "retries": 0,
                        }}),
                    )
                    .unwrap(),
                    template: AutoTaskTemplate {
                        title: "Review landings".into(),
                        description: String::new(),
                        acceptance_criteria: vec![],
                        task_type: TaskType::Chore,
                        tags: vec![],
                        required_tools: vec![],
                        context_files: vec![],
                        priority: TaskPriority::Medium,
                        complexity: None,
                        crew: None,
                        status: TaskStatus::Backlog,
                    },
                    dedupe: DedupePolicy::SkipIfOpen,
                },
            )
            .unwrap();
            let mut auto_task = state(&fixture, "auto-task", "review");
            for i in 0..1000 {
                let commit = format!("{i:040x}");
                auto_task.pending_commits.push(commit.clone());
                auto_task
                    .unresolved
                    .insert(commit.clone(), format!("Evidence unavailable {i}"));
                auto_task.associations.insert(commit, None);
            }
            seed(&fixture, &auto_task);
            let server = fixture.server(false);
            for (path, field, name) in [
                (
                    "/api/routines?workspace=ws_http_fixture",
                    "routines",
                    "pilot",
                ),
                (
                    "/api/auto-tasks?workspace=ws_http_fixture",
                    "definitions",
                    "review",
                ),
            ] {
                let response = server.get(path);
                assert_eq!(response.status(), 200);
                let bytes = response.bytes().unwrap();
                assert!(
                    bytes.len() < 50_000,
                    "poll response must stay under 50 KB: {} bytes",
                    bytes.len()
                );
                let body: Value = serde_json::from_slice(&bytes).unwrap();
                let diagnostic = &body[field]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["name"] == name)
                    .unwrap()["automation"]["state"];
                if field == "routines" {
                    let members = &diagnostic["members"];
                    assert_eq!(
                        members["counts"],
                        json!({"pending":999,"fresh":251,"ready":125,"withheld":1000,"failed":200})
                    );
                    assert_eq!(members["withheld"].as_object().unwrap().len(), 20);
                    assert_eq!(
                        members["withheld"]["member-0000"],
                        "Waiting for dependency 0"
                    );
                    assert_eq!(members["failed"].as_object().unwrap().len(), 20);
                    assert_eq!(members["active"]["member"]["key"], "member-0999");
                    assert!(members.get("pending").is_none() && members.get("assessed").is_none());
                } else {
                    assert_eq!(diagnostic["counts"]["pending_commits"], 1000);
                    assert_eq!(diagnostic["counts"]["unresolved"], 1000);
                    assert_eq!(diagnostic["unresolved"].as_object().unwrap().len(), 20);
                    assert!(
                        diagnostic.get("pending_commits").is_none()
                            && diagnostic.get("associations").is_none()
                    );
                }
            }
            for (kind, name, expected) in [
                ("routine", "pilot", &routine),
                ("auto-task", "review", &auto_task),
            ] {
                let path = format!("/api/automation/{kind}/{name}/state");
                assert_eq!(server.get(&path).status(), 400);
                assert_eq!(
                    server.get(&format!("{path}?workspace=unknown")).status(),
                    404
                );
                let full = json_ok(server.get(&format!("{path}?workspace=ws_http_fixture")));
                assert_eq!(
                    full["state"],
                    json!(expected),
                    "full retained state is unchanged and on demand"
                );
            }
            assert_eq!(
                server
                    .get("/api/automation/invalid/pilot/state?workspace=ws_http_fixture")
                    .status(),
                404
            );
            assert_eq!(
                server
                    .get("/api/automation/routine/missing/state?workspace=ws_http_fixture")
                    .status(),
                404
            );
        },
    );
}

/// A state-triggered routine fires through its automation, not the cron fire
/// store, so the latest run it admitted is its last fire once that is newer
/// than any cron fire recorded before the routine became state-triggered.
#[test]
fn routine_last_fire_reports_the_newer_state_triggered_run() {
    isolated(
        "automation::routine_last_fire_reports_the_newer_state_triggered_run",
        || {
            let fixture = Fixture::new();
            fixture.job("task_pilot_pipeline");
            let routines = fixture.work.join("routines");
            fs::create_dir_all(&routines).unwrap();
            fs::write(routines.join("pilot.yaml"), format!(
                "schemaVersion: 1\nname: pilot\nenabled: false\ntarget: job:task_pilot_pipeline\ntrigger:\n  state:\n    kind: preparation_eligible\n    owner_machine: {}\n    branch: agent-main\n    debounce_minutes: 2\n    max_wait_minutes: 10\n    max_items: 50\n    retries: 1\n    deadline_minutes: 90\n",
                fixture.runtime.stored().automation_machine_identity().unwrap()
            )).unwrap();
            let store = orbit_core::test_support::fixture_store::Store::open(
                &fixture.global.join("orbit.db"),
            )
            .unwrap();
            let slot = "2026-09-20T23:00:00+00:00";
            orbit_core::app::routine::record_fire_intent(
                &store,
                &RoutineFireIntentParams {
                    routine_name: "pilot".into(),
                    slot: slot.into(),
                    attempt: 1,
                    source_workspace: "fixture".into(),
                },
                true,
                Utc::now(),
            )
            .unwrap();
            store
                .write(|tx| {
                    tx.routine().update_fire(
                        ("pilot", slot, 1),
                        RoutineFireState::Dispatched,
                        Some("jrun-cron-fire"),
                        None,
                    )
                })
                .unwrap();
            store
                .write(|tx| {
                    tx.routine().update_fire(
                        ("pilot", slot, 1),
                        RoutineFireState::Succeeded,
                        None,
                        None,
                    )
                })
                .unwrap();
            let server = fixture.server(false);
            let last_fire = || {
                json_ok(server.get("/api/routines?workspace=ws_http_fixture"))["routines"][0]["last_fire"].clone()
            };
            assert_eq!(last_fire()["run_id"], "jrun-cron-fire");
            let cold = json_ok(server.get("/api/routines?workspace=ws_http_fixture"));
            let warm = json_ok(server.get("/api/routines"));
            assert_eq!(
                cold, warm,
                "host memo shares the complete status across workspace selections"
            );
            let definition = routines.join("pilot.yaml");
            let raw = fs::read_to_string(&definition).unwrap();
            fs::write(&definition, raw.replace("enabled: false", "enabled: true")).unwrap();
            let barrier = std::sync::Barrier::new(4);
            let responses = std::thread::scope(|scope| {
                (0..4)
                    .map(|_| {
                        scope.spawn(|| {
                            barrier.wait();
                            json_ok(server.get("/api/routines?workspace=ws_http_fixture"))
                        })
                    })
                    .collect::<Vec<_>>()
                    .into_iter()
                    .map(|thread| thread.join().unwrap())
                    .collect::<Vec<_>>()
            });
            let changed = &responses[0];
            assert!(
                responses.iter().all(|response| response == changed),
                "concurrent invalidated polls share one computation"
            );
            assert_eq!(
                changed["routines"][0]["enabled"], true,
                "a definition edit invalidates the next poll"
            );
            // Restore the disabled routine so inspection has no Git prerequisites.
            fs::write(&definition, raw).unwrap();
            let restored = json_ok(server.get("/api/routines?workspace=ws_http_fixture"));
            assert_eq!(restored["routines"][0]["enabled"], false);
            let config = fixture.global.join("config.toml");
            let raw_config = fs::read_to_string(&config).unwrap();
            fs::write(
                &config,
                raw_config.replace("http-fixture", "renamed-fixture"),
            )
            .unwrap();
            let configured = json_ok(server.get("/api/routines?workspace=ws_http_fixture"));
            assert_eq!(
                configured["machine_name"], "renamed-fixture",
                "workspace settings and host config invalidate the next poll"
            );
            fs::write(&config, raw_config).unwrap();

            // newest_fire orders parsed created_at. started_at on the HTTP
            // fire is that timestamp, so the state-triggered run is stamped
            // strictly after the cron fire without waiting out a second.
            let cron_started =
                DateTime::parse_from_rfc3339(last_fire()["started_at"].as_str().unwrap())
                    .unwrap()
                    .with_timezone(&Utc);
            let mut run = fixture.seed_run(
                "jrun-state-fire",
                "task_pilot_pipeline",
                JobRunState::Success,
            );
            run.created_at = cron_started + Duration::milliseconds(1);
            let mut pipeline =
                PipelineState::new(run.run_id.clone(), run.job_id.clone(), json!({}));
            pipeline.trigger = Some(JobRunTrigger::state_routine("pilot", "consumer-fixture"));
            fixture
                .runtime
                .stored()
                .sqlite_store()
                .unwrap()
                .write(|tx| {
                    tx.job_run().put(
                        &fixture.runtime.base().workspace_id().unwrap(),
                        &run,
                        Some(&pipeline),
                    )
                })
                .unwrap();
            // An unrelated routine's run in the same job never becomes this routine's fire.
            let other = fixture.seed_run(
                "jrun-other-fire",
                "task_pilot_pipeline",
                JobRunState::Failed,
            );
            let mut other_pipeline =
                PipelineState::new(other.run_id.clone(), other.job_id.clone(), json!({}));
            other_pipeline.trigger = Some(JobRunTrigger::state_routine(
                "someone-else",
                "consumer-other",
            ));
            fixture
                .runtime
                .stored()
                .sqlite_store()
                .unwrap()
                .write(|tx| {
                    tx.job_run().put(
                        &fixture.runtime.base().workspace_id().unwrap(),
                        &other,
                        Some(&other_pipeline),
                    )
                })
                .unwrap();

            let fire =
                within_routine_freshness(last_fire, |fire| fire["run_id"] == "jrun-state-fire");
            assert_eq!(fire["run_id"], "jrun-state-fire", "{fire}");
            assert_eq!(fire["state"], "succeeded", "{fire}");
            assert_eq!(
                DateTime::parse_from_rfc3339(fire["started_at"].as_str().unwrap()).unwrap(),
                run.created_at,
                "the fire is timed by its run: {fire}"
            );
        },
    );
}

/// A condition routine's admitted runs are its fire history: the condition
/// dispatcher stamps `JobRunTrigger::condition_routine`, so the shared
/// trigger query serves them once the status projection lets condition
/// routines through. Failures feed the ordinary streak [ORB-20266].
#[test]
fn routine_last_fire_reports_condition_triggered_runs() {
    isolated(
        "automation::routine_last_fire_reports_condition_triggered_runs",
        || {
            let fixture = Fixture::new();
            fixture.job("cond_pipeline");
            let routines = fixture.work.join("routines");
            fs::create_dir_all(&routines).unwrap();
            fs::write(
                routines.join("condfire.yaml"),
                "schemaVersion: 1\nname: condfire\nenabled: true\ntarget: job:cond_pipeline\ntrigger:\n  condition:\n    scope: task\n    when: \"task.status == 'done'\"\n",
            )
            .unwrap();
            let start = DateTime::parse_from_rfc3339("2026-10-20T06:00:00Z")
                .unwrap()
                .with_timezone(&Utc);
            let mut failed =
                fixture.seed_run("jrun-cond-failed", "cond_pipeline", JobRunState::Failed);
            failed.created_at = start;
            failed.started_at = Some(start);
            failed.finished_at = Some(start + Duration::minutes(1));
            let mut pipeline =
                PipelineState::new(failed.run_id.clone(), failed.job_id.clone(), json!({}));
            pipeline.trigger = Some(JobRunTrigger::condition_routine(
                "condfire",
                "condition-consumer",
                "fire-1",
            ));
            fixture
                .runtime
                .stored()
                .sqlite_store()
                .unwrap()
                .write(|tx| {
                    tx.job_run().put(
                        &fixture.runtime.base().workspace_id().unwrap(),
                        &failed,
                        Some(&pipeline),
                    )
                })
                .unwrap();
            // Same job, different routine: never this routine's fire.
            let other = fixture.seed_run("jrun-cond-other", "cond_pipeline", JobRunState::Failed);
            let mut other_pipeline =
                PipelineState::new(other.run_id.clone(), other.job_id.clone(), json!({}));
            other_pipeline.trigger = Some(JobRunTrigger::condition_routine(
                "someone-else",
                "condition-consumer",
                "fire-9",
            ));
            fixture
                .runtime
                .stored()
                .sqlite_store()
                .unwrap()
                .write(|tx| {
                    tx.job_run().put(
                        &fixture.runtime.base().workspace_id().unwrap(),
                        &other,
                        Some(&other_pipeline),
                    )
                })
                .unwrap();

            let server = fixture.server(false);
            let status = || {
                json_ok(server.get("/api/routines?workspace=ws_http_fixture"))["routines"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["name"] == "condfire")
                    .unwrap()
                    .clone()
            };
            let row = status();
            assert_eq!(
                row["recent_fires"].as_array().unwrap().len(),
                1,
                "only the condition run admitted for this routine: {}",
                row["recent_fires"]
            );
            assert_eq!(row["last_fire"]["run_id"], "jrun-cond-failed", "{row}");
            assert_eq!(row["last_fire"]["state"], "failed", "{row}");
            assert_eq!(row["last_fire"], row["recent_fires"][0], "{row}");
            assert_eq!(
                row["failure_streak"],
                json!({
                    "count": 1,
                    "since": start.to_rfc3339(),
                    "truncated": false,
                }),
                "{row}"
            );

            // A newer success breaks the streak and becomes the last fire.
            let admitted_at = start + Duration::minutes(20);
            let mut succeeded =
                fixture.seed_run("jrun-cond-ok", "cond_pipeline", JobRunState::Success);
            succeeded.created_at = admitted_at;
            succeeded.started_at = Some(admitted_at);
            succeeded.finished_at = Some(admitted_at + Duration::minutes(1));
            let mut ok_pipeline = PipelineState::new(
                succeeded.run_id.clone(),
                succeeded.job_id.clone(),
                json!({}),
            );
            ok_pipeline.trigger = Some(JobRunTrigger::condition_routine(
                "condfire",
                "condition-consumer",
                "fire-2",
            ));
            fixture
                .runtime
                .stored()
                .sqlite_store()
                .unwrap()
                .write(|tx| {
                    tx.job_run().put(
                        &fixture.runtime.base().workspace_id().unwrap(),
                        &succeeded,
                        Some(&ok_pipeline),
                    )
                })
                .unwrap();
            let row = within_routine_freshness(status, |row| {
                row["last_fire"]["run_id"] == "jrun-cond-ok"
            });
            assert_eq!(row["last_fire"]["run_id"], "jrun-cond-ok", "{row}");
            assert_eq!(row["last_fire"]["state"], "succeeded", "{row}");
            assert_eq!(row["recent_fires"].as_array().unwrap().len(), 2, "{row}");
            assert_eq!(
                row["failure_streak"],
                json!({"count": 0, "since": null, "truncated": false}),
                "{row}"
            );
        },
    );
}

// Public HTTP projection: a fire is a scheduled slot, not each retry attempt.
// Timestamps are seeded explicitly so chronology never depends on host timing.
fn record_fire(
    store: &orbit_core::test_support::fixture_store::Store,
    fixture: &Fixture,
    name: &str,
    at: DateTime<Utc>,
    attempt: u32,
    state: RoutineFireState,
) {
    let slot = at.to_rfc3339();
    orbit_core::app::routine::record_fire_intent(
        store,
        &RoutineFireIntentParams {
            routine_name: name.into(),
            slot: slot.clone(),
            attempt,
            source_workspace: "fixture".into(),
        },
        true,
        at,
    )
    .unwrap();
    if !matches!(state, RoutineFireState::Error | RoutineFireState::Skipped) {
        store
            .write(|tx| {
                tx.routine().update_fire(
                    (name, &slot, attempt),
                    RoutineFireState::Dispatched,
                    Some(&format!("jrun-{name}-{}-{attempt}", at.timestamp())),
                    None,
                )
            })
            .unwrap();
    }
    store
        .write(|tx| {
            tx.routine()
                .update_fire((name, &slot, attempt), state, None, None)
        })
        .unwrap();
    let global =
        orbit_core::test_support::fixture_store::Store::open(&fixture.global.join("orbit.db"))
            .unwrap();
    global.with_transaction(|tx| {
        tx.connection().execute(
            "UPDATE routine_fires SET created_at = ?1, updated_at = ?2 WHERE routine_name = ?3 AND slot = ?1 AND attempt = ?4",
            (&slot, (at + Duration::minutes(1)).to_rfc3339(), name, attempt),
        ).map_err(|error| orbit_common::OrbitError::Store(error.to_string()))?;
        Ok(())
    }).unwrap();
}

#[test]
fn routine_fire_history_counts_slots_and_stops_at_non_failures() {
    isolated(
        "automation::routine_fire_history_counts_slots_and_stops_at_non_failures",
        || {
            let fixture = Fixture::new();
            fixture.job("watch_pipeline");
            let routines = fixture.work.join("routines");
            fs::create_dir_all(&routines).unwrap();
            for name in ["watch", "empty"] {
                fs::write(routines.join(format!("{name}.yaml")), format!(
                    "schemaVersion: 1\nname: {name}\nenabled: true\ntarget: job:watch_pipeline\ntrigger: {{cron: '*/20 * * * *'}}\n"
                )).unwrap();
            }
            let store = orbit_core::test_support::fixture_store::Store::open(
                &fixture.global.join("orbit.db"),
            )
            .unwrap();
            let start = DateTime::parse_from_rfc3339("2026-10-10T06:00:00Z")
                .unwrap()
                .with_timezone(&Utc);
            for i in 0..13 {
                let outcome = match i {
                    0 => RoutineFireState::Succeeded,
                    11 => RoutineFireState::TimedOut,
                    12 => RoutineFireState::Error,
                    _ => RoutineFireState::Failed,
                };
                record_fire(
                    &store,
                    &fixture,
                    "watch",
                    start + Duration::minutes(i * 20),
                    1,
                    outcome,
                );
            }
            let server = fixture.server(false);
            let status = || {
                let payload = json_ok(server.get("/api/routines?workspace=ws_http_fixture"));
                payload["routines"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["name"] == "watch")
                    .unwrap()
                    .clone()
            };
            let row = status();
            assert_eq!(row["recent_fires"].as_array().unwrap().len(), 10);
            assert_eq!(row["recent_fires"][0]["state"], "error");
            assert_eq!(row["recent_fires"][0]["run_id"], Value::Null);
            assert_eq!(row["recent_fires"][1]["state"], "timed_out");
            assert_eq!(row["recent_fires"][1]["ok"], false);
            assert_eq!(row["recent_fires"][1]["duration_ms"], 60_000);
            assert_eq!(row["recent_fires"][0], row["last_fire"]);
            assert_eq!(
                row["failure_streak"],
                json!({
                    "count": 12, "since": (start + Duration::minutes(20)).to_rfc3339(), "truncated": false
                })
            );
            let empty = json_ok(server.get("/api/routines?workspace=ws_http_fixture"))["routines"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["name"] == "empty")
                .unwrap()
                .clone();
            assert_eq!(empty["recent_fires"], json!([]));
            assert_eq!(empty["failure_streak"]["count"], 0);
            assert!(empty["failure_streak"]["since"].is_null());

            // An older slot's successful retry breaks the streak without adding a dot.
            record_fire(
                &store,
                &fixture,
                "watch",
                start + Duration::minutes(200),
                2,
                RoutineFireState::Succeeded,
            );
            let row = status();
            assert_eq!(row["failure_streak"]["count"], 2);
            assert_eq!(row["recent_fires"][2]["attempt"], 2);
            assert_eq!(row["recent_fires"][2]["state"], "succeeded");
            assert_eq!(
                row["recent_fires"][3]["slot"],
                (start + Duration::minutes(180)).to_rfc3339()
            );

            for (i, outcome) in [
                RoutineFireState::Dispatched,
                RoutineFireState::Skipped,
                RoutineFireState::Succeeded,
            ]
            .into_iter()
            .enumerate()
            {
                record_fire(
                    &store,
                    &fixture,
                    "watch",
                    start + Duration::minutes(260 + i as i64 * 20),
                    1,
                    outcome,
                );
                assert_eq!(
                    status()["failure_streak"],
                    json!({"count": 0, "since": null, "truncated": false})
                );
            }
        },
    );
}

#[test]
fn routine_streak_merges_automation_history_and_marks_bounded_history() {
    isolated(
        "automation::routine_streak_merges_automation_history_and_marks_bounded_history",
        || {
            let fixture = Fixture::new();
            fixture.job("review_pipeline");
            let routines = fixture.work.join("routines");
            fs::create_dir_all(&routines).unwrap();
            fs::write(routines.join("review.yaml"),
                "schemaVersion: 1\nname: review\nenabled: false\ntarget: job:review_pipeline\ntrigger:\n  deliveries_landed: {branch: agent-main, threshold: 1, max_wait_minutes: 10, coverage: landed_code_review_v1, max_items: 20, retries: 0}\n"
            ).unwrap();
            let store = orbit_core::test_support::fixture_store::Store::open(
                &fixture.global.join("orbit.db"),
            )
            .unwrap();
            let start = DateTime::parse_from_rfc3339("2026-10-10T06:00:00Z")
                .unwrap()
                .with_timezone(&Utc);
            record_fire(
                &store,
                &fixture,
                "review",
                start,
                1,
                RoutineFireState::Failed,
            );
            record_fire(
                &store,
                &fixture,
                "review",
                start,
                2,
                RoutineFireState::Failed,
            );
            // The workspace run query can also return retained cron attempts.
            // Neither the superseded attempt nor its current run is another fire.
            for attempt in 1..=2 {
                let mut run = fixture.seed_run(
                    &format!("jrun-review-{}-{attempt}", start.timestamp()),
                    "review_pipeline",
                    JobRunState::Failed,
                );
                run.created_at = start;
                let mut pipeline =
                    PipelineState::new(run.run_id.clone(), run.job_id.clone(), json!({}));
                pipeline.trigger = Some(JobRunTrigger::routine("review", start.to_rfc3339()));
                fixture
                    .runtime
                    .stored()
                    .sqlite_store()
                    .unwrap()
                    .write(|tx| {
                        tx.job_run().put(
                            &fixture.runtime.base().workspace_id().unwrap(),
                            &run,
                            Some(&pipeline),
                        )
                    })
                    .unwrap();
            }
            for i in 1..4 {
                let mut run = fixture.seed_run(
                    &format!("jrun-delivery-{i}"),
                    "review_pipeline",
                    JobRunState::Failed,
                );
                run.created_at = start + Duration::minutes(i * 20);
                run.started_at = Some(run.created_at);
                run.finished_at = Some(run.created_at + Duration::minutes(1));
                let mut pipeline =
                    PipelineState::new(run.run_id.clone(), run.job_id.clone(), json!({}));
                pipeline.trigger =
                    Some(JobRunTrigger::state_routine("review", "delivery-consumer"));
                fixture
                    .runtime
                    .stored()
                    .sqlite_store()
                    .unwrap()
                    .write(|tx| {
                        tx.job_run().put(
                            &fixture.runtime.base().workspace_id().unwrap(),
                            &run,
                            Some(&pipeline),
                        )
                    })
                    .unwrap();
            }
            // Same job, different routine: must never break this routine's streak.
            let other = fixture.seed_run(
                "jrun-other-success",
                "review_pipeline",
                JobRunState::Success,
            );
            let mut pipeline =
                PipelineState::new(other.run_id.clone(), other.job_id.clone(), json!({}));
            pipeline.trigger = Some(JobRunTrigger::state_routine("other", "other-consumer"));
            fixture
                .runtime
                .stored()
                .sqlite_store()
                .unwrap()
                .write(|tx| {
                    tx.job_run().put(
                        &fixture.runtime.base().workspace_id().unwrap(),
                        &other,
                        Some(&pipeline),
                    )
                })
                .unwrap();
            let server = fixture.server(false);
            let status = || {
                json_ok(server.get("/api/routines?workspace=ws_http_fixture"))["routines"][0]
                    .clone()
            };
            let row = status();
            assert_eq!(
                row["failure_streak"],
                json!({"count": 4, "since": start.to_rfc3339(), "truncated": false})
            );
            assert_eq!(row["recent_fires"].as_array().unwrap().len(), 4);
            assert_eq!(row["recent_fires"][0]["run_id"], "jrun-delivery-3");
            assert_eq!(row["recent_fires"][0], row["last_fire"]);

            // Bound the read without presenting the retained count as exact, or
            // extending it past unseen cron history with older automation runs.
            for i in 4..105 {
                record_fire(
                    &store,
                    &fixture,
                    "review",
                    start + Duration::minutes(i * 20),
                    1,
                    RoutineFireState::Failed,
                );
            }
            let row = status();
            assert_eq!(row["recent_fires"].as_array().unwrap().len(), 10);
            assert_eq!(
                row["failure_streak"],
                json!({
                    "count": 100, "since": (start + Duration::minutes(100)).to_rfc3339(), "truncated": true
                })
            );
        },
    );
}

/// Audit rows unrelated to routines land in the same database file as fires
/// and pauses. They must not invalidate the host memo (every busy host would
/// recompute the whole report per poll), while a recorded fire still must.
#[test]
fn routine_health_memo_ignores_unrelated_audit_writes_but_sees_new_fires() {
    isolated(
        "automation::routine_health_memo_ignores_unrelated_audit_writes_but_sees_new_fires",
        || {
            let fixture = Fixture::new();
            fixture.job("watch_pipeline");
            let routines = fixture.work.join("routines");
            fs::create_dir_all(&routines).unwrap();
            fs::write(
                routines.join("watch.yaml"),
                "schemaVersion: 1\nname: watch\nenabled: true\ntarget: job:watch_pipeline\ntrigger: {cron: '*/20 * * * *'}\n",
            )
            .unwrap();
            let server = fixture.server(false);
            let read = || json_ok(server.get("/api/routines?workspace=ws_http_fixture"));
            let first = read();
            assert!(first["routines"][0]["last_fire"].is_null());

            let database = rusqlite::Connection::open(fixture.global.join("orbit.db")).unwrap();
            for i in 0..3 {
                database
                    .execute(
                        "INSERT INTO audit_events (execution_id, timestamp, command, role, status, \
                         exit_code, duration_ms, working_directory, pid) \
                         VALUES (?1, '2026-11-06T00:00:00Z', 'task', 'agent', 'ok', 0, 1, '/', 1)",
                        [format!("unrelated-{i}")],
                    )
                    .unwrap();
                assert_eq!(
                    read()["generated_at"],
                    first["generated_at"],
                    "an unrelated audit write is served from the memo"
                );
            }

            let store = orbit_core::test_support::fixture_store::Store::open(
                &fixture.global.join("orbit.db"),
            )
            .unwrap();
            let slot = "2026-10-10T06:00:00+00:00";
            orbit_core::app::routine::record_fire_intent(
                &store,
                &RoutineFireIntentParams {
                    routine_name: "watch".into(),
                    slot: slot.into(),
                    attempt: 1,
                    source_workspace: "fixture".into(),
                },
                true,
                Utc::now(),
            )
            .unwrap();
            store
                .write(|tx| {
                    tx.routine().update_fire(
                        ("watch", slot, 1),
                        RoutineFireState::Dispatched,
                        Some("jrun-new-fire"),
                        None,
                    )
                })
                .unwrap();
            let after = read();
            assert_eq!(
                after["routines"][0]["last_fire"]["run_id"], "jrun-new-fire",
                "a recorded fire invalidates the memo at once"
            );
            store
                .write(|tx| {
                    tx.routine().update_fire(
                        ("watch", slot, 1),
                        RoutineFireState::Succeeded,
                        None,
                        None,
                    )
                })
                .unwrap();
            assert_eq!(
                read()["routines"][0]["last_fire"]["state"],
                "succeeded",
                "a fire outcome invalidates the memo at once"
            );
            store
                .write(|tx| tx.routine().insert_pause("watch", "tester"))
                .unwrap();
            assert!(
                !read()["routines"][0]["paused_at"].is_null(),
                "a pause invalidates the memo at once"
            );
        },
    );
}

#[test]
fn routine_breaker_status_reports_server_computed_trial_phase_and_expected_time() {
    isolated(
        "automation::routine_breaker_status_reports_server_computed_trial_phase_and_expected_time",
        || {
            let fixture = Fixture::new();
            for job in [
                "cron_pipeline",
                "task_pilot_pipeline",
                "delivery_pipeline",
                "cond_pipeline",
            ] {
                fixture.job(job);
            }
            let machine = fixture
                .runtime
                .stored()
                .automation_machine_identity()
                .unwrap();
            let routines = fixture.work.join("routines");
            fs::create_dir_all(&routines).unwrap();
            fs::write(
                routines.join("cron_trial.yaml"),
                "schemaVersion: 1\nname: cron_trial\nenabled: true\ntarget: job:cron_pipeline\ntrigger: {cron: '0 * * * *'}\n",
            )
            .unwrap();
            fs::write(
                routines.join("state_watch.yaml"),
                format!(
                    "schemaVersion: 1\nname: state_watch\nenabled: true\ntarget: job:task_pilot_pipeline\ntrigger:\n  state:\n    kind: preparation_eligible\n    owner_machine: {machine}\n    branch: agent-main\n    debounce_minutes: 2\n    max_wait_minutes: 10\n    max_items: 50\n    retries: 1\n    deadline_minutes: 90\n"
                ),
            )
            .unwrap();
            fs::write(
                routines.join("delivery_watch.yaml"),
                "schemaVersion: 1\nname: delivery_watch\nenabled: true\ntarget: job:delivery_pipeline\ntrigger:\n  deliveries_landed: {branch: agent-main, threshold: 1, max_wait_minutes: 10, coverage: landed_code_review_v1, max_items: 20, retries: 0}\n",
            )
            .unwrap();
            fs::write(
                routines.join("cond_watch.yaml"),
                "schemaVersion: 1\nname: cond_watch\nenabled: true\ntarget: job:cond_pipeline\ntrigger:\n  condition:\n    scope: task\n    when: \"task.status == 'done'\"\n",
            )
            .unwrap();

            let store = orbit_core::test_support::fixture_store::Store::open(
                &fixture.global.join("orbit.db"),
            )
            .unwrap();
            let now = Utc::now();
            let admitted_at = now - Duration::minutes(2);
            let set_breaker = |record: RoutineBreakerRecord, event: &str| {
                store
                    .write(|tx| {
                        tx.routine().put_breaker(&record)?;
                        tx.routine().insert_breaker_event(&RoutineBreakerEvent {
                            routine_name: record.routine_name.clone(),
                            event: event.into(),
                            actor: "sweep".into(),
                            detail: record.trial_reason.clone(),
                            run_id: None,
                            at: now.to_rfc3339(),
                        })
                    })
                    .unwrap();
            };

            // 1. Armed cron trial with no non-ignored fire after admission.
            record_fire(
                &store,
                &fixture,
                "cron_trial",
                admitted_at - Duration::hours(1),
                1,
                RoutineFireState::Failed,
            );
            record_fire(
                &store,
                &fixture,
                "cron_trial",
                admitted_at + Duration::seconds(10),
                1,
                RoutineFireState::Skipped,
            );
            let updated_at = admitted_at.to_rfc3339();
            let cron_record = RoutineBreakerRecord {
                routine_name: "cron_trial".into(),
                source_workspace: "fixture".into(),
                state: RoutineBreakerState::Open,
                error_class: Some("failed".into()),
                last_run_id: Some("jrun-prev".into()),
                tripped_at: Some((admitted_at - Duration::minutes(20)).to_rfc3339()),
                trips: 1,
                next_trial_at: Some((admitted_at - Duration::minutes(5)).to_rfc3339()),
                orbit_build: None,
                trial_started_at: Some(admitted_at.to_rfc3339()),
                trial_reason: Some("backoff".into()),
                bypass_requested_at: None,
                floor_at: None,
                updated_at: updated_at.clone(),
            };
            set_breaker(cron_record.clone(), "trial");

            let server = fixture.server(false);
            let row = |name: &str| -> Value {
                let payload = json_ok(server.get("/api/routines?workspace=ws_http_fixture"));
                payload["routines"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|entry| entry["name"] == name)
                    .unwrap_or_else(|| panic!("missing routine {name}: {payload}"))
                    .clone()
            };

            let armed_cron = row("cron_trial");
            let breaker = &armed_cron["breaker"];
            assert_eq!(breaker["state"], "open");
            assert_eq!(breaker["tripped"], true);
            assert_eq!(breaker["error_class"], "failed");
            assert_eq!(breaker["last_run_id"], "jrun-prev");
            assert_eq!(breaker["trips"], 1);
            assert_eq!(breaker["next_trial_at"], updated_at);
            assert_eq!(breaker["trial_started_at"], admitted_at.to_rfc3339());
            assert_eq!(breaker["trial_reason"], "backoff");
            assert!(breaker["bypass_requested_at"].is_null());
            assert_eq!(breaker["trial_phase"], "armed", "{breaker}");
            assert_eq!(
                breaker["trial_expected_at"], armed_cron["next_due"],
                "{armed_cron}"
            );
            // A tripped routine's next evaluation is its trial's expected
            // time, never the breaker's admission stamp [ORB-36757].
            assert_eq!(armed_cron["state"], "tripped", "{armed_cron}");
            assert_eq!(
                armed_cron["next_evaluation"]["at"], armed_cron["next_due"],
                "tripped timed trial uses only its expected time: {armed_cron}"
            );

            // 2. In-flight cron trial once a non-skipped fire is created after admission.
            let trial_slot = (admitted_at + Duration::seconds(30)).to_rfc3339();
            orbit_core::app::routine::record_fire_intent(
                &store,
                &RoutineFireIntentParams {
                    routine_name: "cron_trial".into(),
                    slot: trial_slot.clone(),
                    attempt: 1,
                    source_workspace: "fixture".into(),
                },
                true,
                Utc::now(),
            )
            .unwrap();
            store
                .write(|tx| {
                    tx.routine().update_fire(
                        ("cron_trial", &trial_slot, 1),
                        RoutineFireState::Dispatched,
                        Some("jrun-cron-trial"),
                        None,
                    )
                })
                .unwrap();
            let global = orbit_core::test_support::fixture_store::Store::open(
                &fixture.global.join("orbit.db"),
            )
            .unwrap();
            global
                .with_transaction(|tx| {
                    tx.connection()
                        .execute(
                            "UPDATE routine_fires SET created_at = ?1, updated_at = ?1 \
                             WHERE routine_name = 'cron_trial' AND slot = ?1 AND attempt = 1",
                            [&trial_slot],
                        )
                        .map_err(|error| orbit_common::OrbitError::Store(error.to_string()))?;
                    Ok(())
                })
                .unwrap();
            let in_flight_cron = row("cron_trial");
            assert_eq!(
                in_flight_cron["breaker"]["trial_phase"], "in_flight",
                "{in_flight_cron}"
            );
            assert!(
                in_flight_cron["breaker"]["trial_expected_at"].is_null(),
                "{in_flight_cron}"
            );
            assert_eq!(in_flight_cron["state"], "tripped", "{in_flight_cron}");
            assert!(
                in_flight_cron["next_evaluation"]["at"].is_null(),
                "running trial shows no next-evaluation timestamp: {in_flight_cron}"
            );

            // 3. Settled trial awaiting sweep and closed breaker report "none".
            store
                .write(|tx| {
                    tx.routine().update_fire(
                        ("cron_trial", &trial_slot, 1),
                        RoutineFireState::Succeeded,
                        None,
                        None,
                    )
                })
                .unwrap();
            let settled_cron = row("cron_trial");
            assert_eq!(
                settled_cron["breaker"]["trial_phase"], "none",
                "{settled_cron}"
            );
            assert!(settled_cron["breaker"]["trial_expected_at"].is_null());

            let closed_at = now + Duration::seconds(1);
            set_breaker(
                RoutineBreakerRecord {
                    state: RoutineBreakerState::Closed,
                    trips: 0,
                    next_trial_at: None,
                    trial_started_at: None,
                    trial_reason: None,
                    bypass_requested_at: None,
                    floor_at: Some(closed_at.to_rfc3339()),
                    updated_at: closed_at.to_rfc3339(),
                    ..cron_record.clone()
                },
                "closed",
            );
            let closed_cron = row("cron_trial");
            assert_eq!(closed_cron["breaker"]["tripped"], false);
            assert_eq!(closed_cron["breaker"]["trial_phase"], "none");
            assert!(closed_cron["breaker"]["trial_expected_at"].is_null());

            // 4. Backoff-waiting and bypassed cron routine keep an expected instant.
            let reopened_at = now + Duration::seconds(2);
            let future_trial = (now + Duration::minutes(25)).to_rfc3339();
            set_breaker(
                RoutineBreakerRecord {
                    state: RoutineBreakerState::Open,
                    next_trial_at: Some(future_trial.clone()),
                    trial_started_at: None,
                    trial_reason: None,
                    bypass_requested_at: None,
                    updated_at: reopened_at.to_rfc3339(),
                    ..cron_record.clone()
                },
                "tripped",
            );
            let backoff_cron = row("cron_trial");
            assert_eq!(backoff_cron["breaker"]["trial_phase"], "armed");
            assert_eq!(backoff_cron["breaker"]["trial_expected_at"], future_trial);

            assert!(
                orbit_core::app::routine::request_breaker_bypass(
                    &store,
                    "cron_trial",
                    "human:test"
                )
                .unwrap()
            );
            let pending_bypass_cron = row("cron_trial");
            assert_eq!(pending_bypass_cron["breaker"]["trial_phase"], "armed");
            let expected_bypass = DateTime::parse_from_rfc3339(
                pending_bypass_cron["breaker"]["trial_expected_at"]
                    .as_str()
                    .unwrap(),
            )
            .unwrap()
            .with_timezone(&Utc);
            assert!(
                expected_bypass >= now - Duration::seconds(5)
                    && expected_bypass <= Utc::now() + Duration::seconds(5),
                "bypassed cron trial expects immediate next-tick execution: {pending_bypass_cron}"
            );

            // 5. Event-driven routines (state, delivery, condition): bypassed trials stay armed
            //    with null expected time (waiting for an event), then switch to in_flight once
            //    an automation-admitted run starts after trial_started_at.
            let workspace_id = fixture.runtime.base().workspace_id().unwrap();
            for (index, (name, job_id, trigger)) in [
                (
                    "state_watch",
                    "task_pilot_pipeline",
                    JobRunTrigger::state_routine("state_watch", "consumer-state"),
                ),
                (
                    "delivery_watch",
                    "delivery_pipeline",
                    JobRunTrigger::state_routine("delivery_watch", "consumer-delivery"),
                ),
                (
                    "cond_watch",
                    "cond_pipeline",
                    JobRunTrigger::condition_routine("cond_watch", "consumer-cond", "fire-1"),
                ),
            ]
            .into_iter()
            .enumerate()
            {
                let seed_at = Utc::now() + Duration::seconds(index as i64 * 10);
                set_breaker(
                    RoutineBreakerRecord {
                        routine_name: name.into(),
                        source_workspace: "fixture".into(),
                        state: RoutineBreakerState::Open,
                        error_class: Some("failed".into()),
                        last_run_id: None,
                        tripped_at: Some((now - Duration::minutes(30)).to_rfc3339()),
                        trips: 1,
                        next_trial_at: Some((now + Duration::minutes(15)).to_rfc3339()),
                        orbit_build: None,
                        trial_started_at: None,
                        trial_reason: None,
                        bypass_requested_at: None,
                        floor_at: None,
                        updated_at: seed_at.to_rfc3339(),
                    },
                    "tripped",
                );
                assert!(
                    orbit_core::app::routine::request_breaker_bypass(&store, name, "human:test")
                        .unwrap()
                );
                let pending = row(name);
                assert_eq!(pending["breaker"]["trial_phase"], "armed", "{pending}");
                assert!(
                    pending["breaker"]["trial_expected_at"].is_null(),
                    "event-driven pending bypass has no scheduled instant: {pending}"
                );
                assert_eq!(pending["state"], "tripped", "{pending}");
                assert!(
                    pending["next_evaluation"]["at"].is_null(),
                    "event trial shows no next-evaluation timestamp: {pending}"
                );

                let event_admitted = seed_at + Duration::seconds(5);
                set_breaker(
                    RoutineBreakerRecord {
                        routine_name: name.into(),
                        source_workspace: "fixture".into(),
                        state: RoutineBreakerState::Open,
                        error_class: Some("failed".into()),
                        last_run_id: None,
                        tripped_at: Some((now - Duration::minutes(30)).to_rfc3339()),
                        trips: 1,
                        next_trial_at: Some((now + Duration::minutes(15)).to_rfc3339()),
                        orbit_build: None,
                        trial_started_at: Some(event_admitted.to_rfc3339()),
                        trial_reason: Some("bypass".into()),
                        bypass_requested_at: None,
                        floor_at: None,
                        updated_at: event_admitted.to_rfc3339(),
                    },
                    "trial",
                );
                let armed = row(name);
                assert_eq!(armed["breaker"]["trial_phase"], "armed", "{armed}");
                assert!(
                    armed["breaker"]["trial_expected_at"].is_null(),
                    "event-driven armed bypass waits for an event: {armed}"
                );
                assert_eq!(armed["state"], "tripped", "{armed}");
                assert!(
                    armed["next_evaluation"]["at"].is_null(),
                    "event trial shows no next-evaluation timestamp: {armed}"
                );

                let mut run =
                    fixture.seed_run(&format!("jrun-{name}-trial"), job_id, JobRunState::Running);
                run.created_at = event_admitted + Duration::seconds(5);
                run.started_at = Some(run.created_at);
                let mut pipeline =
                    PipelineState::new(run.run_id.clone(), run.job_id.clone(), json!({}));
                pipeline.trigger = Some(trigger);
                fixture
                    .runtime
                    .stored()
                    .sqlite_store()
                    .unwrap()
                    .write(|tx| tx.job_run().put(&workspace_id, &run, Some(&pipeline)))
                    .unwrap();

                let running = within_routine_freshness(
                    || row(name),
                    |entry| entry["breaker"]["trial_phase"] == "in_flight",
                );
                assert_eq!(running["breaker"]["trial_phase"], "in_flight", "{running}");
                assert!(
                    running["breaker"]["trial_expected_at"].is_null(),
                    "{running}"
                );
                assert_eq!(running["state"], "tripped", "{running}");
                assert!(
                    running["next_evaluation"]["at"].is_null(),
                    "running event trial shows no next-evaluation timestamp: {running}"
                );
            }
        },
    );
}

#[test]
fn event_routine_breaker_trial_held_stays_open_until_bypass_or_reset() {
    isolated(
        "automation::event_routine_breaker_trial_held_stays_open_until_bypass_or_reset",
        || {
            use orbit_core::app::routine::DiscoveredWorkspaces;

            struct TestWorkspace<'a>(&'a Fixture);

            impl orbit_core::app::routine::RoutineWorkspaceProvider for TestWorkspace<'_> {
                fn discover_workspaces(
                    &self,
                    _: &std::path::Path,
                ) -> Result<DiscoveredWorkspaces, orbit_common::OrbitError> {
                    let registry = orbit_registry::workspace_registry::load_registry_from(
                        &orbit_registry::workspace_registry::registry_path_for(&self.0.global),
                    )?;
                    Ok(orbit_core::app::routine::DiscoveredWorkspaces {
                        entries: vec![(registry.workspaces[0].clone(), self.0.runtime.clone())],
                        ..Default::default()
                    })
                }
            }

            let fixture = Fixture::new();
            fixture.job("cond_pipeline");
            let routines = fixture.work.join("routines");
            fs::create_dir_all(&routines).unwrap();
            fs::write(
                routines.join("cond_trial.yaml"),
                "schemaVersion: 1\nname: cond_trial\nenabled: true\ntarget: job:cond_pipeline\ntrigger:\n  condition:\n    scope: task\n    when: \"task.status == 'done'\"\n",
            )
            .unwrap();

            let store = orbit_core::test_support::fixture_store::Store::open(
                &fixture.global.join("orbit.db"),
            )
            .unwrap();
            let workspace_id = fixture.runtime.base().workspace_id().unwrap();
            let provider = TestWorkspace(&fixture);
            let machine = || orbit_core::app::routine::RoutineMachineIdentity {
                machine_id: "fixture-machine".into(),
                machine_name: "fixture-machine".into(),
            };
            let sweep = |now: DateTime<Utc>, dry_run: bool| {
                let outcome = orbit_core::test_support::run_sweep_at(
                    &fixture.global,
                    orbit_core::app::routine::SweepOptions {
                        dry_run,
                        ..Default::default()
                    },
                    machine(),
                    &provider,
                    now,
                )
                .unwrap();
                outcome
                    .reports
                    .into_iter()
                    .find(|report| report.routine == "cond_trial")
                    .unwrap_or_else(|| panic!("missing sweep report for cond_trial"))
            };
            let breaker = || {
                store
                    .read()
                    .unwrap()
                    .routine()
                    .breaker("cond_trial")
                    .unwrap()
                    .unwrap()
            };
            let set_breaker = |record: RoutineBreakerRecord, event: &str, at: DateTime<Utc>| {
                store
                    .write(|tx| {
                        tx.routine().put_breaker(&record)?;
                        tx.routine().insert_breaker_event(&RoutineBreakerEvent {
                            routine_name: record.routine_name.clone(),
                            event: event.into(),
                            actor: "sweep".into(),
                            detail: record.trial_reason.clone(),
                            run_id: None,
                            at: at.to_rfc3339(),
                        })
                    })
                    .unwrap();
            };
            let seed_event_run = |run_id: &str, state: JobRunState, created_at: DateTime<Utc>| {
                let mut run = fixture.seed_run(run_id, "cond_pipeline", state);
                run.created_at = created_at;
                run.started_at = Some(created_at);
                run.finished_at = Some(created_at + Duration::seconds(1));
                let mut pipeline =
                    PipelineState::new(run.run_id.clone(), run.job_id.clone(), json!({}));
                pipeline.trigger = Some(JobRunTrigger::condition_routine(
                    "cond_trial",
                    "consumer-cond",
                    run_id,
                ));
                fixture
                    .runtime
                    .stored()
                    .sqlite_store()
                    .unwrap()
                    .write(|tx| tx.job_run().put(&workspace_id, &run, Some(&pipeline)))
                    .unwrap();
            };

            let server = fixture.server(false);
            let row = || -> Value {
                let payload = json_ok(server.get("/api/routines?workspace=ws_http_fixture"));
                payload["routines"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|entry| entry["name"] == "cond_trial")
                    .unwrap_or_else(|| panic!("missing routine cond_trial: {payload}"))
                    .clone()
            };

            // 1. A held event trial is not reported as succeeded, consumes its admission,
            //    and leaves the breaker open across live and dry-run sweeps.
            let t0 = Utc::now() - Duration::minutes(5);
            let open_trial = RoutineBreakerRecord {
                routine_name: "cond_trial".into(),
                source_workspace: "fixture".into(),
                state: RoutineBreakerState::Open,
                error_class: Some("failed".into()),
                last_run_id: Some("jrun-prev".into()),
                tripped_at: Some((t0 - Duration::minutes(20)).to_rfc3339()),
                trips: 1,
                next_trial_at: Some((t0 + Duration::minutes(15)).to_rfc3339()),
                orbit_build: None,
                trial_started_at: Some(t0.to_rfc3339()),
                trial_reason: Some("backoff".into()),
                bypass_requested_at: None,
                floor_at: None,
                updated_at: t0.to_rfc3339(),
            };
            set_breaker(open_trial.clone(), "trial", t0);
            seed_event_run(
                "jrun-cond-held",
                JobRunState::Held,
                t0 + Duration::seconds(10),
            );

            let held_row = row();
            assert_eq!(
                held_row["last_fire"]["run_id"], "jrun-cond-held",
                "{held_row}"
            );
            assert_eq!(held_row["last_fire"]["state"], "skipped", "{held_row}");
            assert!(held_row["last_fire"]["ok"].is_null(), "{held_row}");
            assert_eq!(held_row["last_fire"]["detail"], "run held", "{held_row}");
            assert_eq!(held_row["breaker"]["tripped"], true, "{held_row}");
            assert_eq!(held_row["breaker"]["trial_phase"], "none", "{held_row}");
            assert!(
                held_row["breaker"]["trial_expected_at"].is_null(),
                "{held_row}"
            );

            let live_report = sweep(t0 + Duration::seconds(20), false);
            assert_eq!(live_report.action, "skipped", "{live_report:?}");
            assert_eq!(
                live_report.reason.as_deref(),
                Some("breaker_open"),
                "{live_report:?}"
            );
            let after_held = breaker();
            assert_eq!(after_held.state, RoutineBreakerState::Open);
            assert_eq!(after_held.trial_started_at, Some(t0.to_rfc3339()));
            assert!(after_held.bypass_requested_at.is_none());

            let dry_report = sweep(t0 + Duration::seconds(25), true);
            assert_eq!(dry_report.action, "skipped", "{dry_report:?}");
            assert_eq!(
                dry_report.reason.as_deref(),
                Some("breaker_open"),
                "{dry_report:?}"
            );

            // 2. Requesting a new bypass arms a fresh trial; a genuinely successful run closes it.
            assert!(
                orbit_core::app::routine::request_breaker_bypass(
                    &store,
                    "cond_trial",
                    "human:test"
                )
                .unwrap()
            );
            let bypass_pending =
                within_routine_freshness(row, |entry| entry["breaker"]["trial_phase"] == "armed");
            assert_eq!(
                bypass_pending["breaker"]["trial_phase"], "armed",
                "{bypass_pending}"
            );
            assert!(
                bypass_pending["breaker"]["trial_expected_at"].is_null(),
                "{bypass_pending}"
            );

            let rearm_at = t0 + Duration::seconds(30);
            let rearm_report = sweep(rearm_at, false);
            assert_ne!(
                rearm_report.reason.as_deref(),
                Some("breaker_open"),
                "{rearm_report:?}"
            );
            let rearmed = breaker();
            assert_eq!(rearmed.state, RoutineBreakerState::Open);
            assert_eq!(rearmed.trial_started_at, Some(rearm_at.to_rfc3339()));
            assert_eq!(rearmed.trial_reason.as_deref(), Some("bypass"));
            assert!(rearmed.bypass_requested_at.is_none());

            seed_event_run(
                "jrun-cond-ok",
                JobRunState::Success,
                rearm_at + Duration::seconds(10),
            );
            let ok_row = within_routine_freshness(row, |entry| {
                entry["last_fire"]["run_id"] == "jrun-cond-ok"
            });
            assert_eq!(ok_row["last_fire"]["state"], "succeeded", "{ok_row}");
            assert_eq!(ok_row["last_fire"]["ok"], true, "{ok_row}");

            let close_report = sweep(rearm_at + Duration::seconds(20), false);
            assert_ne!(
                close_report.reason.as_deref(),
                Some("breaker_open"),
                "{close_report:?}"
            );
            let closed = breaker();
            assert_eq!(closed.state, RoutineBreakerState::Closed);
            assert_eq!(closed.trips, 0);
            assert!(closed.trial_started_at.is_none());

            let closed_row =
                within_routine_freshness(row, |entry| entry["breaker"]["tripped"] == false);
            assert_eq!(closed_row["breaker"]["state"], "closed", "{closed_row}");

            // 3. After another held trial, an operator reset also closes the breaker.
            let t1 = rearm_at + Duration::minutes(1);
            set_breaker(
                RoutineBreakerRecord {
                    state: RoutineBreakerState::Open,
                    trips: 1,
                    next_trial_at: Some((t1 + Duration::minutes(15)).to_rfc3339()),
                    trial_started_at: Some(t1.to_rfc3339()),
                    trial_reason: Some("bypass".into()),
                    bypass_requested_at: None,
                    floor_at: None,
                    updated_at: t1.to_rfc3339(),
                    ..open_trial
                },
                "trial",
                t1,
            );
            seed_event_run(
                "jrun-cond-held-2",
                JobRunState::Held,
                t1 + Duration::seconds(10),
            );
            let held_again = sweep(t1 + Duration::seconds(20), false);
            assert_eq!(held_again.action, "skipped", "{held_again:?}");
            assert_eq!(
                held_again.reason.as_deref(),
                Some("breaker_open"),
                "{held_again:?}"
            );
            assert_eq!(breaker().state, RoutineBreakerState::Open);

            let env = orbit_common::Env::capture();
            let scheduler = orbit_core::app::routine::RoutineStore {
                env: &env,
                opener: orbit_core::app::workspace::store_opener(),
                global_root: &fixture.global,
            };
            let report = orbit_core::app::routine::routine_statuses_with_providers(
                scheduler,
                machine(),
                &provider,
                t1 + Duration::seconds(25),
            )
            .unwrap();
            let reset = orbit_core::app::routine::control_listed_routine_breaker(
                scheduler,
                &report,
                "cond_trial",
                Some(("fixture", None)),
                orbit_core::app::routine::RoutineBreakerAction::Reset,
                "human:test",
            )
            .unwrap()
            .unwrap();
            assert_eq!(
                reset,
                orbit_core::app::routine::RoutineBreakerOutcome::Changed
            );
            assert_eq!(breaker().state, RoutineBreakerState::Closed);
            let reset_row =
                within_routine_freshness(row, |entry| entry["breaker"]["tripped"] == false);
            assert_eq!(reset_row["breaker"]["state"], "closed", "{reset_row}");
        },
    );
}

#[test]
fn event_routine_bypass_stays_spent_after_job_history_rolls_forward() {
    isolated(
        "automation::event_routine_bypass_stays_spent_after_job_history_rolls_forward",
        || {
            use orbit_core::app::routine::DiscoveredWorkspaces;
            use orbit_core::test_support::fixture_store::contract::JobRunQuery;

            struct TestWorkspace<'a>(&'a Fixture);

            impl orbit_core::app::routine::RoutineWorkspaceProvider for TestWorkspace<'_> {
                fn discover_workspaces(
                    &self,
                    _: &std::path::Path,
                ) -> Result<DiscoveredWorkspaces, orbit_common::OrbitError> {
                    let registry = orbit_registry::workspace_registry::load_registry_from(
                        &orbit_registry::workspace_registry::registry_path_for(&self.0.global),
                    )?;
                    Ok(orbit_core::app::routine::DiscoveredWorkspaces {
                        entries: vec![(registry.workspaces[0].clone(), self.0.runtime.clone())],
                        ..Default::default()
                    })
                }
            }

            let fixture = Fixture::new();
            fixture.job("cond_pipeline");
            let routines = fixture.work.join("routines");
            fs::create_dir_all(&routines).unwrap();
            fs::write(
                routines.join("cond_bypass.yaml"),
                "schemaVersion: 1\nname: cond_bypass\nenabled: true\ntarget: job:cond_pipeline\ntrigger:\n  condition:\n    scope: task\n    when: \"task.status == 'done'\"\n",
            )
            .unwrap();

            let store = orbit_core::test_support::fixture_store::Store::open(
                &fixture.global.join("orbit.db"),
            )
            .unwrap();
            let workspace_id = fixture.runtime.base().workspace_id().unwrap();
            let sqlite = fixture.runtime.stored().sqlite_store().unwrap();
            let provider = TestWorkspace(&fixture);
            let machine = || orbit_core::app::routine::RoutineMachineIdentity {
                machine_id: "fixture-machine".into(),
                machine_name: "fixture-machine".into(),
            };
            let sweep = |now: DateTime<Utc>, dry_run: bool| {
                let outcome = orbit_core::test_support::run_sweep_at(
                    &fixture.global,
                    orbit_core::app::routine::SweepOptions {
                        dry_run,
                        ..Default::default()
                    },
                    machine(),
                    &provider,
                    now,
                )
                .unwrap();
                outcome
                    .reports
                    .into_iter()
                    .find(|report| report.routine == "cond_bypass")
                    .unwrap_or_else(|| panic!("missing sweep report for cond_bypass"))
            };
            let breaker = || {
                store
                    .read()
                    .unwrap()
                    .routine()
                    .breaker("cond_bypass")
                    .unwrap()
                    .unwrap()
            };

            let t0 = Utc::now() - Duration::minutes(10);
            store
                .write(|tx| {
                    tx.routine().put_breaker(&RoutineBreakerRecord {
                        routine_name: "cond_bypass".into(),
                        source_workspace: "fixture".into(),
                        state: RoutineBreakerState::Open,
                        error_class: Some("failed".into()),
                        last_run_id: Some("jrun-prev".into()),
                        tripped_at: Some((t0 - Duration::minutes(20)).to_rfc3339()),
                        trips: 1,
                        next_trial_at: Some((t0 - Duration::minutes(1)).to_rfc3339()),
                        orbit_build: None,
                        trial_started_at: Some(t0.to_rfc3339()),
                        trial_reason: Some("bypass".into()),
                        bypass_requested_at: None,
                        floor_at: None,
                        updated_at: t0.to_rfc3339(),
                    })?;
                    tx.routine().insert_breaker_event(&RoutineBreakerEvent {
                        routine_name: "cond_bypass".into(),
                        event: "trial".into(),
                        actor: "sweep".into(),
                        detail: Some("bypass".into()),
                        run_id: None,
                        at: t0.to_rfc3339(),
                    })
                })
                .unwrap();

            // Dispatched event bypass settles skipped, then 205 newer invocations
            // of the same job push it outside the ordinary 200-run sweep window.
            let mut spent = fixture.seed_run(
                "jrun-cond-bypass-skipped",
                "cond_pipeline",
                JobRunState::Skipped,
            );
            spent.created_at = t0 + Duration::seconds(10);
            spent.started_at = Some(spent.created_at);
            spent.finished_at = Some(spent.created_at + Duration::seconds(1));
            let mut spent_pipeline =
                PipelineState::new(spent.run_id.clone(), spent.job_id.clone(), json!({}));
            spent_pipeline.trigger = Some(JobRunTrigger::condition_routine(
                "cond_bypass",
                "consumer-cond",
                "jrun-cond-bypass-skipped",
            ));
            sqlite
                .write(|tx| {
                    tx.job_run()
                        .put(&workspace_id, &spent, Some(&spent_pipeline))?;
                    for i in 0..205 {
                        let mut other = spent.clone();
                        other.run_id = format!("jrun-cond-other-{i:03}");
                        other.state = JobRunState::Success;
                        other.created_at = t0 + Duration::seconds(20 + i);
                        other.scheduled_at = other.created_at;
                        other.started_at = Some(other.created_at);
                        other.finished_at = Some(other.created_at + Duration::seconds(1));
                        let pipeline = (i % 2 == 0).then(|| {
                            let mut p = PipelineState::new(
                                other.run_id.clone(),
                                other.job_id.clone(),
                                json!({}),
                            );
                            p.trigger = Some(JobRunTrigger::condition_routine(
                                "other_routine",
                                "consumer-other",
                                &other.run_id,
                            ));
                            p
                        });
                        tx.job_run().put(&workspace_id, &other, pipeline.as_ref())?;
                    }
                    Ok(())
                })
                .unwrap();

            // Confirm the spent run is genuinely outside the job-wide 200-run window.
            let windowed = fixture
                .runtime
                .stored()
                .stores()
                .jobs()
                .list_job_runs_filtered(&JobRunQuery {
                    job_id: Some("cond_pipeline".into()),
                    trigger_routine: Some("cond_bypass".into()),
                    among_newest_of_job: Some(200),
                    limit: Some(20),
                    include_steps: false,
                    ..JobRunQuery::default()
                })
                .unwrap();
            assert!(
                windowed.is_empty(),
                "expected spent bypass to roll outside among_newest_of_job=200: {windowed:?}"
            );

            let server = fixture.server(false);
            let row = || -> Value {
                let payload = json_ok(server.get("/api/routines?workspace=ws_http_fixture"));
                payload["routines"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|entry| entry["name"] == "cond_bypass")
                    .unwrap_or_else(|| panic!("missing routine cond_bypass: {payload}"))
                    .clone()
            };

            // Before the first sweep observes it, both status and scheduler agree
            // the bypass is spent (no operator request pending).
            let before = row();
            assert_eq!(before["breaker"]["tripped"], true, "{before}");
            assert_eq!(before["breaker"]["trial_phase"], "none", "{before}");
            assert!(before["breaker"]["trial_expected_at"].is_null(), "{before}");

            let dry_before = sweep(t0 + Duration::minutes(5), true);
            assert_eq!(dry_before.action, "skipped", "{dry_before:?}");
            assert_eq!(
                dry_before.reason.as_deref(),
                Some("breaker_open"),
                "{dry_before:?}"
            );

            let live = sweep(t0 + Duration::minutes(5) + Duration::seconds(10), false);
            assert_eq!(live.action, "skipped", "{live:?}");
            assert_eq!(live.reason.as_deref(), Some("breaker_open"), "{live:?}");
            let consumed = breaker();
            assert_eq!(consumed.state, RoutineBreakerState::Open);
            assert_eq!(consumed.trial_started_at, Some(t0.to_rfc3339()));
            assert_eq!(consumed.trial_reason.as_deref(), Some("consumed"));
            assert!(consumed.bypass_requested_at.is_none());
            let events = store
                .read()
                .unwrap()
                .routine()
                .breaker_events("cond_bypass", 10)
                .unwrap();
            assert_eq!(events[0].event, "trial_consumed");
            assert_eq!(events[0].detail.as_deref(), Some("bypass"));
            assert_eq!(
                events[0].run_id.as_deref(),
                Some("jrun-cond-bypass-skipped")
            );

            // Subsequent sweeps stay open and no new run is admitted for this routine.
            let repeat = sweep(t0 + Duration::minutes(5) + Duration::seconds(20), false);
            assert_eq!(repeat.action, "skipped", "{repeat:?}");
            assert_eq!(repeat.reason.as_deref(), Some("breaker_open"), "{repeat:?}");
            let dry_after = sweep(t0 + Duration::minutes(5) + Duration::seconds(30), true);
            assert_eq!(dry_after.action, "skipped", "{dry_after:?}");
            assert_eq!(
                dry_after.reason.as_deref(),
                Some("breaker_open"),
                "{dry_after:?}"
            );
            let after_status = row();
            assert_eq!(
                after_status["breaker"]["trial_phase"], "none",
                "{after_status}"
            );
            let routine_runs = fixture
                .runtime
                .stored()
                .stores()
                .jobs()
                .list_job_runs_filtered(&JobRunQuery {
                    job_id: Some("cond_pipeline".into()),
                    trigger_routine: Some("cond_bypass".into()),
                    limit: Some(20),
                    include_steps: false,
                    ..JobRunQuery::default()
                })
                .unwrap();
            assert_eq!(routine_runs.len(), 1, "{routine_runs:?}");

            // A new operator bypass request arms again in both status and sweep.
            assert!(
                orbit_core::app::routine::request_breaker_bypass(
                    &store,
                    "cond_bypass",
                    "human:test"
                )
                .unwrap()
            );
            let pending =
                within_routine_freshness(row, |entry| entry["breaker"]["trial_phase"] == "armed");
            assert_eq!(pending["breaker"]["trial_phase"], "armed", "{pending}");
            assert!(
                pending["breaker"]["trial_expected_at"].is_null(),
                "{pending}"
            );

            let rearm_at = t0 + Duration::minutes(6);
            let rearm = sweep(rearm_at, false);
            assert_ne!(rearm.reason.as_deref(), Some("breaker_open"), "{rearm:?}");
            let rearmed = breaker();
            assert_eq!(rearmed.state, RoutineBreakerState::Open);
            assert_eq!(rearmed.trial_started_at, Some(rearm_at.to_rfc3339()));
            assert_eq!(rearmed.trial_reason.as_deref(), Some("bypass"));
            assert!(rearmed.bypass_requested_at.is_none());
        },
    );
}

#[test]
fn accepted_evidence_rejects_blank_workspace() {
    isolated(
        "automation::accepted_evidence_rejects_blank_workspace",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            for workspace in ["", "%20"] {
                let response = server.get(&format!(
                    "/api/automation/routine/test/coverage/batch/evidence?workspace={workspace}"
                ));
                assert_eq!(response.status(), 400);
                let body: Value = response.json().unwrap();
                assert_eq!(body["error"], "select a workspace");
            }
        },
    );
}
