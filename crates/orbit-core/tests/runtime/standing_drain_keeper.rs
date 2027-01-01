//! The standing-drain keeper's crash breaker latches: once `max_failed_resubmits`
//! keeper drains fail within an hour, `drain_breaker_open` stays reported until
//! a person starts a drain, however much time has passed. Checked at the
//! public `orbit.attention` boundary with keeper drains seeded in the store.

use chrono::{DateTime, Duration, Utc};
use orbit_core::adapter::command::ToolEntryPoint;
use orbit_core::runtime::JobRuns;
use orbit_core::runtime::Run;
use orbit_store::contract::{DrainIntentRecord, DrainIntentState};
use orbit_types::tool::{McpCapability, ToolSessionContext};
use orbit_types::workflow::{
    JobRunState, JobRunTrigger, PipelineState, WORKSPACE_AUTO_PIPELINE_JOB,
};
use serde_json::{Value, json};
use std::sync::Arc;
use tempfile::TempDir;

const KEEPER: &str = "standing-drain-keeper";

struct Fixture {
    _root: TempDir,
    runtime: Run,
    jobs: Arc<JobRuns>,
}

impl Fixture {
    fn new() -> Self {
        let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let global = root.path().join("home/.orbit");
        let orbit = root.path().join("repo/.orbit");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(&orbit).unwrap();
        std::fs::write(
            orbit.join("config.toml"),
            "[workflow.standing_drain]\nenabled = true\nmax_failed_resubmits = 3\n",
        )
        .unwrap();
        let runtime = orbit_core::composition::from_roots(&global, &orbit).unwrap();
        let jobs = orbit_core::runtime::JobRuns::shared(
            runtime.stored().sqlite_store().unwrap(),
            runtime.base().workspace_id().unwrap(),
        );
        Self {
            _root: root,
            runtime,
            jobs,
        }
    }

    fn intent_on(&self, updated_at: DateTime<Utc>) -> DrainIntentRecord {
        self.intent(DrainIntentState::On, updated_at)
    }

    fn intent_paused(&self, updated_at: DateTime<Utc>) -> DrainIntentRecord {
        self.intent(DrainIntentState::Paused, updated_at)
    }

    fn intent(&self, intent: DrainIntentState, updated_at: DateTime<Utc>) -> DrainIntentRecord {
        self.jobs
            .record_drain_intent(&DrainIntentRecord {
                intent,
                actor: "tester".into(),
                source: "cli".into(),
                reason: None,
                updated_at,
                last_started_at: None,
            })
            .unwrap()
    }

    /// A keeper drain that ended `failed` at `finished_at`.
    fn failed_keeper_drain(&self, finished_at: DateTime<Utc>) {
        let run = self
            .jobs
            .insert_job_run(
                WORKSPACE_AUTO_PIPELINE_JOB,
                1,
                Utc::now(),
                Some(json!({})),
                None,
            )
            .unwrap();
        self.jobs
            .mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
            .unwrap();
        let mut state = PipelineState::new(run.run_id.clone(), run.job_id, json!({}));
        state.trigger = Some(JobRunTrigger::state_routine(KEEPER, KEEPER));
        self.jobs.write_run_state(&run.run_id, &state).unwrap();
        self.jobs
            .finalize_job_run(&run.run_id, JobRunState::Failed, finished_at, Some(1))
            .unwrap();
    }

    fn breaker_items(&self) -> Vec<Value> {
        let session = ToolSessionContext {
            effective_capabilities: [McpCapability::Operator].into(),
            ..Default::default()
        };
        let response =
            orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
                &self.runtime,
                "orbit.attention",
                json!({"kind": "drain_breaker_open"}),
                None,
                None,
                ToolEntryPoint::Mcp,
                session,
            )
            .unwrap()
            .value;
        response["items"].as_array().cloned().unwrap_or_default()
    }
}

fn three_failures_in_an_hour_stay_open_after_the_hour_passes() {
    let fixture = Fixture::new();
    let now = Utc::now();
    fixture.intent_on(now - Duration::hours(8));
    // Three failures 11 minutes apart, the newest 3 hours ago: the window a
    // rolling count would have closed long since.
    for minutes_ago in [200, 189, 178] {
        fixture.failed_keeper_drain(now - Duration::minutes(minutes_ago));
    }
    let items = fixture.breaker_items();
    assert_eq!(
        items.len(),
        1,
        "breaker must stay open past the hour: {items:?}"
    );
    assert_eq!(items[0]["detail"]["failed_in_last_hour"], 3, "{items:?}");
    let workspace_id = fixture.runtime.base().workspace_id().unwrap();
    assert_eq!(items[0]["next"]["tool"], "orbit.workflow", "{items:?}");
    assert_eq!(
        items[0]["next"]["input"],
        json!({
            "action": "auto",
            "mode": "start",
            "for_seconds": 86_400,
            "workspace": workspace_id,
        }),
        "{items:?}"
    );
    assert_eq!(
        items[0]["next"]["command"], "orbit run auto --for 24h",
        "{items:?}"
    );
    let registry = fixture.runtime.host().tool_registry();
    let (op, call) = registry
        .resolve_tool_call(
            items[0]["next"]["tool"].as_str().unwrap(),
            items[0]["next"]["input"].clone(),
        )
        .unwrap();
    assert_eq!(
        registry.check_input(&op, &call).unwrap(),
        Vec::<String>::new()
    );
    let view = orbit_core::app::run::standing_drain_keeper_view(fixture.runtime.host()).unwrap();
    assert!(
        view.breaker.unwrap().open(),
        "readiness reads the same latch"
    );
}

fn a_hand_start_closes_the_latched_breaker() {
    let fixture = Fixture::new();
    let now = Utc::now();
    fixture.intent_on(now - Duration::hours(8));
    for minutes_ago in [200, 189, 178] {
        fixture.failed_keeper_drain(now - Duration::minutes(minutes_ago));
    }
    assert_eq!(fixture.breaker_items().len(), 1);
    // A person starts a drain: the intent is re-recorded after the failed
    // drains were created.
    fixture.intent_on(Utc::now() + Duration::seconds(1));
    assert!(fixture.breaker_items().is_empty());
    assert!(
        !orbit_core::app::run::standing_drain_keeper_view(fixture.runtime.host())
            .unwrap()
            .breaker
            .unwrap()
            .open()
    );
}

fn a_pause_after_a_hand_start_does_not_reopen_the_closed_breaker() {
    for failures in [[200, 189, 178], [40, 30, 20]] {
        let fixture = Fixture::new();
        let now = Utc::now();
        fixture.intent_on(now - Duration::hours(8));
        for minutes_ago in failures {
            fixture.failed_keeper_drain(now - Duration::minutes(minutes_ago));
        }
        assert_eq!(fixture.breaker_items().len(), 1);
        // All seeded runs were created before this start, irrespective of
        // their finish times; pausing must preserve that reset cutoff.
        fixture.intent_on(Utc::now() + Duration::seconds(1));
        fixture.intent_paused(Utc::now() + Duration::seconds(2));
        assert!(fixture.breaker_items().is_empty());
        let readiness = orbit_core::unit::workspace_auto::workspace_auto_readiness(
            &fixture.runtime,
            &[],
            None,
            50,
            &[],
        )
        .unwrap();
        assert_eq!(
            readiness["drain_keeper"]["breaker"]["open"], false,
            "{readiness}"
        );
        let probe = orbit_core::app::doctor::doctor_report_probes()
            .find(|probe| probe.name == "standing-drain")
            .unwrap();
        let rows = probe.run(
            &fixture.runtime,
            &orbit_common::Env::capture(),
            false,
            &super::attention_host_health::NoHost,
        );
        assert!(
            rows[0].message.contains("Crash breaker closed"),
            "{:?}",
            rows
        );
    }
}

fn post_start_failures_still_trip_the_breaker() {
    let fixture = Fixture::new();
    let now = Utc::now();
    fixture.intent_on(now - Duration::minutes(10));
    for minutes_ago in [3, 2, 1] {
        fixture.failed_keeper_drain(now - Duration::minutes(minutes_ago));
    }
    assert_eq!(fixture.breaker_items().len(), 1);
    fixture.intent_paused(Utc::now());
    assert!(fixture.breaker_items().is_empty());
    assert!(
        orbit_core::app::run::standing_drain_keeper_view(fixture.runtime.host())
            .unwrap()
            .breaker
            .unwrap()
            .open()
    );
}

fn failures_spread_over_more_than_an_hour_do_not_trip_the_breaker() {
    let fixture = Fixture::new();
    let now = Utc::now();
    fixture.intent_on(now - Duration::hours(8));
    for minutes_ago in [300, 200, 100] {
        fixture.failed_keeper_drain(now - Duration::minutes(minutes_ago));
    }
    assert!(fixture.breaker_items().is_empty());
}

fn stop_returns_persisted_last_started_at_cutoff() {
    let fixture = Fixture::new();
    let now = Utc::now();
    fixture.intent_on(now - Duration::hours(8));
    for minutes_ago in [200, 189, 178] {
        fixture.failed_keeper_drain(now - Duration::minutes(minutes_ago));
    }
    assert_eq!(fixture.breaker_items().len(), 1);

    let hand_start = fixture.intent_on(Utc::now() + Duration::seconds(1));
    assert!(hand_start.last_started_at.is_some());

    let stopped = orbit_core::app::run::stop_workspace_auto_admissions(
        &fixture.runtime,
        orbit_core::app::run::DrainAdmissionsStopRequest {
            actor: "cli",
            source: "cli",
            reason: Some("pause for check"),
            claim_token: None,
            force: false,
        },
    )
    .unwrap();
    let stored = orbit_core::app::run::workspace_drain_intent(fixture.runtime.stored()).unwrap();
    assert_eq!(stopped.drain_intent.current, stored);
    let current = stopped.drain_intent.current.as_ref().unwrap();
    assert_eq!(current.intent, DrainIntentState::Paused);
    assert_eq!(current.last_started_at, hand_start.last_started_at);
    assert!(fixture.breaker_items().is_empty());
}

fn record_drain_intent_honors_explicit_last_started_at_on_insert_and_update() {
    let base = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
    let t1 = base + Duration::seconds(10);
    let t2 = base + Duration::seconds(20);
    let t3 = base + Duration::seconds(30);
    let t4 = base + Duration::seconds(40);
    let t5 = base + Duration::seconds(50);
    let t6 = base + Duration::seconds(60);
    let t7 = base + Duration::seconds(70);

    // Fresh store: Paused insert with explicit last_started_at stores it.
    let fixture = Fixture::new();
    let inserted_paused = fixture
        .jobs
        .record_drain_intent(&DrainIntentRecord {
            intent: DrainIntentState::Paused,
            actor: "tester".into(),
            source: "cli".into(),
            reason: Some("seed paused".into()),
            updated_at: t2,
            last_started_at: Some(t1),
        })
        .unwrap();
    assert_eq!(inserted_paused.last_started_at, Some(t1));
    assert_eq!(fixture.jobs.drain_intent().unwrap(), Some(inserted_paused));

    // Conflict update: Paused with None atomically retains existing last_started_at.
    let retained = fixture
        .jobs
        .record_drain_intent(&DrainIntentRecord {
            intent: DrainIntentState::Paused,
            actor: "tester".into(),
            source: "cli".into(),
            reason: Some("pause again".into()),
            updated_at: t3,
            last_started_at: None,
        })
        .unwrap();
    assert_eq!(retained.last_started_at, Some(t1));
    assert_eq!(fixture.jobs.drain_intent().unwrap(), Some(retained));

    // Conflict update: Paused with explicit Some(t4) replaces last_started_at.
    let updated_paused = fixture
        .jobs
        .record_drain_intent(&DrainIntentRecord {
            intent: DrainIntentState::Paused,
            actor: "tester".into(),
            source: "cli".into(),
            reason: None,
            updated_at: t5,
            last_started_at: Some(t4),
        })
        .unwrap();
    assert_eq!(updated_paused.last_started_at, Some(t4));
    assert_eq!(fixture.jobs.drain_intent().unwrap(), Some(updated_paused));

    // Conflict update: On with explicit last_started_at != updated_at keeps explicit cutoff.
    let updated_on = fixture
        .jobs
        .record_drain_intent(&DrainIntentRecord {
            intent: DrainIntentState::On,
            actor: "tester".into(),
            source: "cli".into(),
            reason: None,
            updated_at: t7,
            last_started_at: Some(t6),
        })
        .unwrap();
    assert_eq!(updated_on.last_started_at, Some(t6));
    assert_eq!(fixture.jobs.drain_intent().unwrap(), Some(updated_on));

    // Conflict update: On with None defaults last_started_at to updated_at.
    let defaulted_on = fixture
        .jobs
        .record_drain_intent(&DrainIntentRecord {
            intent: DrainIntentState::On,
            actor: "tester".into(),
            source: "cli".into(),
            reason: None,
            updated_at: t7,
            last_started_at: None,
        })
        .unwrap();
    assert_eq!(defaulted_on.last_started_at, Some(t7));
    assert_eq!(fixture.jobs.drain_intent().unwrap(), Some(defaulted_on));

    // Fresh store: On insert with explicit last_started_at != updated_at keeps explicit cutoff.
    let fresh = Fixture::new();
    let inserted_on = fresh
        .jobs
        .record_drain_intent(&DrainIntentRecord {
            intent: DrainIntentState::On,
            actor: "tester".into(),
            source: "cli".into(),
            reason: None,
            updated_at: t7,
            last_started_at: Some(t6),
        })
        .unwrap();
    assert_eq!(inserted_on.last_started_at, Some(t6));
    assert_eq!(fresh.jobs.drain_intent().unwrap(), Some(inserted_on));
}

fn unreadable_keeper_state_warns_with_remediation() {
    let fixture = Fixture::new();
    let store = rusqlite::Connection::open(fixture.runtime.base().global_root().join("orbit.db"))
        .expect("open host store");
    // Drop `audit_events` so `standing_drain_keeper_last_decision` fails while
    // `drain_intents`, `job_runs`, and idle-with-work measurement keep reading.
    store
        .execute_batch("DROP TABLE audit_events;")
        .expect("break keeper last-decision query");
    drop(store);

    assert!(
        orbit_core::app::run::workspace_drain_intent(fixture.runtime.stored()).is_ok(),
        "intent read should still succeed"
    );
    assert!(
        orbit_core::app::run::standing_drain_keeper_view(fixture.runtime.host()).is_err(),
        "keeper view should fail"
    );

    let probe = orbit_core::app::doctor::doctor_report_probes()
        .find(|probe| probe.name == "standing-drain")
        .unwrap();
    let rows = probe.run(
        &fixture.runtime,
        &orbit_common::Env::capture(),
        false,
        &super::attention_host_health::NoHost,
    );
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(
        row.status,
        orbit_core::app::doctor::WorkspaceDoctorStatus::Warning,
        "{row:?}"
    );
    assert!(
        row.message.contains("Standing-drain keeper: unreadable"),
        "{row:?}"
    );
    let remediation = row.remediation.as_deref().unwrap_or_default();
    assert!(
        remediation.contains("audit_events") && remediation.contains("job_runs"),
        "independent keeper failure must name its tables: {row:?}"
    );
}

fn unreadable_intent_with_enabled_keeper_warns_toward_intent_record() {
    let fixture = Fixture::new();
    let workspace_id = fixture.runtime.base().workspace_id().unwrap();
    let store = rusqlite::Connection::open(fixture.runtime.base().global_root().join("orbit.db"))
        .expect("open host store");
    // An intent token this binary cannot read, as a newer binary might write.
    // The fixture enables the keeper, whose view re-reads the intent before
    // either keeper query.
    store
        .execute(
            "INSERT INTO drain_intents (workspace_id, intent, actor, source, reason, updated_at) \
             VALUES (?1, 'hibernate', 'operator', 'cli', NULL, '2026-11-19T00:00:00Z')",
            rusqlite::params![workspace_id],
        )
        .expect("write an unreadable intent row");
    drop(store);

    assert!(
        orbit_core::app::run::workspace_drain_intent(fixture.runtime.stored()).is_err(),
        "intent read should fail"
    );
    assert!(
        orbit_core::app::run::standing_drain_keeper_view(fixture.runtime.host()).is_err(),
        "keeper view should fail on its intent re-read"
    );

    let probe = orbit_core::app::doctor::doctor_report_probes()
        .find(|probe| probe.name == "standing-drain")
        .unwrap();
    let rows = probe.run(
        &fixture.runtime,
        &orbit_common::Env::capture(),
        false,
        &super::attention_host_health::NoHost,
    );
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(
        row.status,
        orbit_core::app::doctor::WorkspaceDoctorStatus::Warning,
        "{row:?}"
    );
    let remediation = row.remediation.as_deref().unwrap_or_default();
    assert!(
        remediation.contains("drain intent record"),
        "remediation must direct to the intent record: {row:?}"
    );
    assert!(
        !remediation.contains("audit_events") && !remediation.contains("job_runs"),
        "intent-read failure must not blame keeper tables: {row:?}"
    );
}

crate::scenario_table!(
    standing_drain_keeper,
    three_failures_in_an_hour_stay_open_after_the_hour_passes,
    a_hand_start_closes_the_latched_breaker,
    a_pause_after_a_hand_start_does_not_reopen_the_closed_breaker,
    post_start_failures_still_trip_the_breaker,
    failures_spread_over_more_than_an_hour_do_not_trip_the_breaker,
    stop_returns_persisted_last_started_at_cutoff,
    record_drain_intent_honors_explicit_last_started_at_on_insert_and_update,
    unreadable_keeper_state_warns_with_remediation,
    unreadable_intent_with_enabled_keeper_warns_toward_intent_record,
);
